//! `Shell.*` through Otter scripts and the `ShellSession` API: state across
//! commands, exit codes on bash, POSIX `sh` (dash where installed) and zsh,
//! escape stripping, interactive commands, `WaitFor`, `Read`/`Write`,
//! `Resize`, closing and dropping, cancellation, `FsAccess` and compose
//! errors. Unix only: the shells are POSIX ones.
#![cfg(all(unix, feature = "pty"))]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use otter_core::fs_access::FsAccess;
use otter_core::service::Services;
use otter_core::{Catalog, Outcome, Var};
use otter_lang::{MemoryFiles, Session, Source};
use otter_shell::session::{
  DEFAULT_BUFFER_LIMIT, Dialect, PtyCommand, PtyTransport, ReadOutcome, ReplyState, ShellSession,
  ShellTransport, Timing, TransportError,
};

fn catalog() -> Catalog {
  Catalog::new(&[otter_core::shards::CATALOG, otter_shell::session::CATALOG])
    .unwrap()
    .with_objects(&[otter_shell::session::OBJECTS])
    .unwrap()
}

struct TempDir(PathBuf);

impl TempDir {
  fn new(test: &str) -> TempDir {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let path = std::env::temp_dir().join(format!(
      "otter-shell-{test}-{}-{}",
      std::process::id(),
      NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).unwrap();
    TempDir(std::fs::canonicalize(path).unwrap())
  }

  fn path(&self) -> &Path {
    &self.0
  }

  fn str(&self) -> &str {
    self.0.to_str().unwrap()
  }
}

impl Drop for TempDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

/// Runs `text` with `services`, ticking until it ends.
fn run_with(text: &str, services: Services) -> Outcome {
  run_until(text, services, None).0
}

/// Runs `text` with `services`, ticking until it ends; with `cancel_when`,
/// stops it as soon as that returns true. The root wire's outcome and how
/// long it took from the stop (or the start, without one).
fn run_until(
  text: &str,
  services: Services,
  cancel_when: Option<&dyn Fn() -> bool>,
) -> (Outcome, Duration) {
  let mut session = Session::new();
  session.set_services(services);
  let mut started = Instant::now();
  let mut finished = session
    .reload(Source::new("t.otr", text), &catalog(), &HashMap::new())
    .unwrap_or_else(|(_, d)| panic!("load failed: {d:?}"));
  while session.running() > 0 {
    if cancel_when.is_some_and(|when| when()) {
      started = Instant::now();
      finished.extend(session.stop());
      break;
    }
    assert!(
      started.elapsed() < Duration::from_secs(60),
      "the script did not finish"
    );
    finished.extend(session.tick());
    std::thread::sleep(Duration::from_millis(1));
  }
  let elapsed = started.elapsed();
  let outcome = finished
    .into_iter()
    .next()
    .expect("the root wire finished")
    .outcome;
  (outcome, elapsed)
}

fn run(text: &str) -> Var {
  match run_with(text, Services::default()) {
    Outcome::Completed(value) => value,
    other => panic!("{other:?}"),
  }
}

fn fails(text: &str, services: Services) -> String {
  match run_with(text, services) {
    Outcome::Failed(e) => e.to_string(),
    other => panic!("expected a failure, got {other:?}"),
  }
}

fn field<'a>(value: &'a Var, key: &str) -> &'a Var {
  value
    .as_table()
    .unwrap_or_else(|| panic!("not a table: {value:?}"))
    .get(key)
    .unwrap_or_else(|| panic!("no {key} in {value:?}"))
}

fn text<'a>(value: &'a Var, key: &str) -> &'a str {
  field(value, key)
    .as_str()
    .unwrap_or_else(|| panic!("{key} is not a String in {value:?}"))
}

/// A command reply's state, exit code and output.
fn reply<'a>(value: &'a Var, key: &str) -> (&'a str, i64, &'a str) {
  let r = field(value, key);
  let Var::Int(code) = field(r, "exit-code") else {
    panic!("{r:?}");
  };
  (text(r, "state"), *code, text(r, "output"))
}

fn completed(value: &Var, key: &str) -> (i64, String) {
  let (state, code, output) = reply(value, key);
  assert_eq!(state, "completed", "{key}: {value:?}");
  (code, output.to_string())
}

/// The script that checks state across commands and exit codes, for the
/// shell `open` starts.
fn state_and_codes(open: &str, dir: &TempDir) -> Var {
  run(&format!(
    r#"{open} = s
"cd {dir} && export MY_VAR=42" | Shell.Exec(s) = a
"pwd" | Shell.Exec(s) = b
"echo $MY_VAR" | Shell.Exec(s) = c
"(exit 42)" | Shell.Exec(s) = d
"false" | Shell.Exec(s) = e
"printf 'no newline'" | Shell.Exec(s) = f
"echo one; echo two >&2; echo three" | Shell.Exec(s) = g
"f() {{ echo in-function; return 7; }}" | Shell.Exec(s) = h
"f" | Shell.Exec(s) = i
{{a: a b: b c: c d: d e: e f: f g: g i: i}}"#,
    dir = dir.str()
  ))
}

fn assert_state_and_codes(value: &Var, dir: &TempDir) {
  assert_eq!(completed(value, "a"), (0, String::new()));
  assert_eq!(completed(value, "b"), (0, dir.str().to_string()));
  assert_eq!(completed(value, "c"), (0, "42".to_string()));
  assert_eq!(completed(value, "d"), (42, String::new()));
  assert_eq!(completed(value, "e"), (1, String::new()));
  assert_eq!(completed(value, "f"), (0, "no newline".to_string()));
  assert_eq!(completed(value, "g"), (0, "one\ntwo\nthree".to_string()));
  assert_eq!(completed(value, "i"), (7, "in-function".to_string()));
}

#[test]
fn state_persists_across_commands_in_the_default_shell() {
  let dir = TempDir::new("state");
  let value = state_and_codes("Shell.Open", &dir);
  assert_state_and_codes(&value, &dir);
}

#[test]
fn posix_sh_keeps_state_and_reports_exit_codes() {
  let dir = TempDir::new("sh");
  let value = state_and_codes(r#"Shell.Open(shell: "/bin/sh")"#, &dir);
  assert_state_and_codes(&value, &dir);
}

#[test]
fn dash_and_zsh_report_exit_codes_where_installed() {
  // dash does not expand `$?` in PS1: the probe must still read it.
  // More shells to try, by path: `OTTER_SHELL_TEST_EXTRA=/a/dash:/b/ksh`.
  let extra = std::env::var("OTTER_SHELL_TEST_EXTRA").unwrap_or_default();
  let mut tried = 0;
  for shell in ["/usr/bin/dash", "/bin/dash", "/usr/bin/zsh", "/bin/zsh"]
    .into_iter()
    .chain(extra.split(':').filter(|s| !s.is_empty()))
  {
    if !Path::new(shell).exists() {
      continue;
    }
    tried += 1;
    let dir = TempDir::new("other");
    let open = format!(r#"Shell.Open(shell: "{shell}")"#);
    let value = state_and_codes(&open, &dir);
    assert_state_and_codes(&value, &dir);
    interactive(&open);
    interrupted(&open);
  }
  eprintln!("shells tried: {tried}");
}

#[test]
fn escape_sequences_are_stripped_unless_raw() {
  let value = run(
    r#"Shell.Open = s
"printf '\\033[1;31mred\\033[0m plain\\n'" | Shell.Exec(s) = a
"printf '\\033[1;31mred\\033[0m plain\\n'" | Shell.Exec(s raw: true) = b
"printf '50%%\\r100%%\\n'" | Shell.Exec(s) = c
{a: a b: b c: c}"#,
  );
  assert_eq!(completed(&value, "a"), (0, "red plain".to_string()));
  let (code, raw) = completed(&value, "b");
  assert_eq!(code, 0);
  assert!(raw.contains("\x1b[1;31mred\x1b[0m plain"), "{raw:?}");
  assert_eq!(completed(&value, "c"), (0, "100%".to_string()));
}

/// A command that asks, answered with `Shell.Send`, in the shell `open`
/// starts.
fn interactive(open: &str) {
  let started = Instant::now();
  let value = run(&format!(
    r#"{open} = s
"printf 'Name? '; read name; echo \"hello $name\"" | Shell.Exec(s interactive-timeout: 30) = a
"Gio" | Shell.Send(s) = b
"echo after" | Shell.Exec(s) = c
{{a: a b: b c: c}}"#
  ));
  let (state, code, output) = reply(&value, "a");
  assert_eq!(
    (state, code, output),
    ("interactive", -1, "Name? "),
    "{open}"
  );
  assert_eq!(
    completed(&value, "b"),
    (0, "hello Gio".to_string()),
    "{open}"
  );
  assert_eq!(completed(&value, "c"), (0, "after".to_string()), "{open}");
  // The question is recognized without waiting out interactive-timeout
  // (30 s).
  assert!(
    started.elapsed() < Duration::from_secs(10),
    "{open}: {:?}",
    started.elapsed()
  );
}

/// Commands left running (waiting for input, timed out) are interrupted by
/// the next `Shell.Exec`, in the shell `open` starts.
fn interrupted(open: &str) {
  let value = run(&format!(
    r#"{open} = s
"cat" | Shell.Exec(s interactive-timeout: 0.3) = a
"echo next" | Shell.Exec(s) = b
"sleep 5" | Shell.Exec(s timeout: 0.3) = c
"echo again" | Shell.Exec(s) = d
{{a: a b: b c: c d: d}}"#
  ));
  assert_eq!(reply(&value, "a").0, "interactive", "{open}");
  assert_eq!(completed(&value, "b"), (0, "next".to_string()), "{open}");
  assert_eq!(reply(&value, "c"), ("timeout", -1, ""), "{open}");
  assert_eq!(completed(&value, "d"), (0, "again".to_string()), "{open}");
}

#[test]
fn an_interactive_command_is_answered_with_send() {
  interactive("Shell.Open");
  interactive(r#"Shell.Open(shell: "/bin/sh")"#);
}

#[test]
fn a_command_left_running_is_interrupted_by_the_next_exec() {
  interrupted("Shell.Open");
  interrupted(r#"Shell.Open(shell: "/bin/sh")"#);
}

#[test]
fn wait_for_matches_promptly_and_times_out_cleanly() {
  let started = Instant::now();
  let value = run(
    r#"Shell.Open = s
"sleep 0.3; echo READY 42; sleep 0.2; echo tail" | Shell.Exec(s interactive-timeout: 0.1) = a
Shell.WaitFor(s "READY (\\d+)") = b
Shell.WaitFor(s "never-printed" timeout: 0.3) = c
Shell.WaitFor(s "tail") = d
{a: a b: b c: c d: d}"#,
  );
  assert_eq!(reply(&value, "a").0, "interactive");
  let b = field(&value, "b");
  assert_eq!(field(b, "matched"), &Var::Bool(true));
  assert!(text(b, "output").ends_with("READY 42"), "{b:?}");
  let c = field(&value, "c");
  assert_eq!(field(c, "matched"), &Var::Bool(false));
  let d = field(&value, "d");
  assert_eq!(field(d, "matched"), &Var::Bool(true));
  assert!(text(d, "output").contains("tail"), "{d:?}");
  assert!(!text(d, "output").contains("READY"), "{d:?}");
  assert!(
    started.elapsed() < Duration::from_secs(15),
    "{:?}",
    started.elapsed()
  );
}

#[test]
fn write_read_resize_and_is_alive() {
  let value = run(
    r#"Shell.Open = s
"true" | Shell.Exec(s) = a
Shell.Read(s) = empty
"echo written-text" | Shell.Write(s newline: true) = w
Shell.Read(s timeout: 5) = got
Shell.Resize(s rows: 40 cols: 100)
"stty size" | Shell.Exec(s) = size
Shell.IsAlive(s) = alive
{empty: empty w: w got: got size: size alive: alive}"#,
  );
  assert_eq!(text(&value, "empty"), "");
  assert_eq!(text(&value, "w"), "echo written-text");
  assert!(text(&value, "got").contains("written-text"), "{value:?}");
  assert_eq!(completed(&value, "size"), (0, "40 100".to_string()));
  assert_eq!(field(&value, "alive"), &Var::Bool(true));
}

#[test]
fn close_is_idempotent_and_later_use_fails() {
  let value = run(
    r#"Shell.Open = s
Shell.IsAlive(s) = before
Shell.Close(s)
Shell.Close(s)
Shell.IsAlive(s) = after
{before: before after: after}"#,
  );
  assert_eq!(field(&value, "before"), &Var::Bool(true));
  assert_eq!(field(&value, "after"), &Var::Bool(false));
  for use_it in [
    r#""echo x" | Shell.Exec(s)"#,
    r#""x" | Shell.Write(s)"#,
    r#"Shell.Read(s)"#,
  ] {
    let message = fails(
      &format!("Shell.Open = s\nShell.Close(s)\n{use_it}"),
      Services::default(),
    );
    assert!(message.contains("closed"), "{use_it}: {message}");
  }
}

#[test]
fn exit_ends_the_session_with_its_status() {
  let value = run(
    r#"Shell.Open = s
"exit 3" | Shell.Exec(s) = a
Shell.IsAlive(s) = alive
{a: a alive: alive}"#,
  );
  assert_eq!(reply(&value, "a").0, "completed");
  assert_eq!(reply(&value, "a").1, 3);
  assert_eq!(field(&value, "alive"), &Var::Bool(false));
  let message = fails(
    "Shell.Open = s\n\"exit 3\" | Shell.Exec(s)\n\"echo\" | Shell.Exec(s)",
    Services::default(),
  );
  assert!(message.contains("exited"), "{message}");
}

fn process_exists(pid: i32) -> bool {
  // SAFETY: signal 0 only checks the process exists.
  unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_gone(pid: i32) -> bool {
  let deadline = Instant::now() + Duration::from_secs(5);
  while Instant::now() < deadline {
    if !process_exists(pid) {
      return true;
    }
    std::thread::sleep(Duration::from_millis(10));
  }
  false
}

#[test]
fn dropping_the_session_ends_the_shell() {
  let started = Instant::now();
  let value = run(
    r#"Shell.Open = s
"echo $$" | Shell.Exec(s) = r
"sleep 300 &" | Shell.Exec(s) = bg
"echo $!" | Shell.Exec(s) = job
{r: r job: job}"#,
  );
  let pid: i32 = completed(&value, "r").1.parse().unwrap();
  let job: i32 = completed(&value, "job").1.parse().unwrap();
  // The session was dropped with the wire: the shell and its job are gone.
  assert!(wait_gone(pid), "shell {pid} still runs");
  assert!(wait_gone(job), "job {job} still runs");
  assert!(started.elapsed() < Duration::from_secs(30));
}

fn read_pid(path: &Path) -> i32 {
  let deadline = Instant::now() + Duration::from_secs(5);
  loop {
    if let Ok(text) = std::fs::read_to_string(path)
      && let Ok(pid) = text.trim().parse()
    {
      return pid;
    }
    assert!(Instant::now() < deadline, "no pid file");
    std::thread::sleep(Duration::from_millis(10));
  }
}

#[test]
fn cancelling_a_blocked_exec_is_prompt() {
  let dir = TempDir::new("cancel-exec");
  let pid_file = dir.path().join("pid");
  // Cancelled once the blocking command runs (it wrote the pid file), not
  // after a fixed time a loaded machine may not meet.
  let ready = || {
    std::fs::read_to_string(&pid_file)
      .is_ok_and(|t| t.ends_with('\n') && t.trim().parse::<i32>().is_ok())
  };
  let (outcome, elapsed) = run_until(
    &format!(
      r#"Shell.Open = s
"echo $$ > {pid}; sleep 30" | Shell.Exec(s interactive-timeout: 60 timeout: 60)"#,
      pid = pid_file.display()
    ),
    Services::default(),
    Some(&ready),
  );
  assert!(matches!(outcome, Outcome::Cancelled), "{outcome:?}");
  assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
  let pid = read_pid(&pid_file);
  assert!(wait_gone(pid), "shell {pid} still runs after cancelling");
}

#[test]
fn cancelling_a_blocked_wait_for_is_prompt() {
  let started = Instant::now();
  let after = || started.elapsed() >= Duration::from_millis(800);
  let (outcome, elapsed) = run_until(
    r#"Shell.Open = s
Shell.WaitFor(s "never" timeout: 60)"#,
    Services::default(),
    Some(&after),
  );
  assert!(matches!(outcome, Outcome::Cancelled), "{outcome:?}");
  assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn the_working_directory_respects_fs_access() {
  let dir = TempDir::new("access");
  std::fs::create_dir(dir.path().join("sub")).unwrap();
  let within = |root: &Path| {
    let mut services = Services::default();
    services.insert_arc(Arc::new(FsAccess::within(root).unwrap()));
    services
  };
  let pwd = |open: &str, services: Services| match run_with(
    &format!("{open} = s\n\"pwd\" | Shell.Exec(s) = r\nr.output"),
    services,
  ) {
    Outcome::Completed(Var::String(ref s)) => s.to_string(),
    other => panic!("{other:?}"),
  };
  // Confined: the root by default, relative paths under it.
  assert_eq!(pwd("Shell.Open", within(dir.path())), dir.str());
  assert_eq!(
    pwd(r#"Shell.Open(cwd: "sub")"#, within(dir.path())),
    dir.path().join("sub").to_str().unwrap()
  );
  // Outside the root, and a file, are refused.
  let message = fails(r#"Shell.Open(cwd: "/")"#, within(dir.path()));
  assert!(
    message.contains("cwd") && message.contains("\"/\""),
    "{message}"
  );
  std::fs::write(dir.path().join("file"), "x").unwrap();
  let message = fails(r#"Shell.Open(cwd: "file")"#, within(dir.path()));
  assert!(message.contains("not a directory"), "{message}");
  // Unrestricted: an absolute path works.
  assert_eq!(
    pwd(
      &format!(r#"Shell.Open(cwd: "{}")"#, dir.str()),
      Services::default()
    ),
    dir.str()
  );
  // Denied: nothing starts.
  let mut services = Services::default();
  services.insert_arc(Arc::new(FsAccess::denied()));
  let message = fails("Shell.Open", services);
  assert!(message.contains("file access is denied"), "{message}");
  // Denied with a read grant: an explicit granted directory works, as it
  // does for `Process.Run`.
  let granted = || {
    let mut services = Services::default();
    services.insert_arc(Arc::new(FsAccess::denied().grant_read(dir.path()).unwrap()));
    services
  };
  assert_eq!(
    pwd(&format!(r#"Shell.Open(cwd: "{}")"#, dir.str()), granted()),
    dir.str()
  );
  let message = fails("Shell.Open", granted());
  assert!(message.contains("file access is denied"), "{message}");
}

#[test]
fn shell_args_and_env_are_used() {
  let value = run(
    r#"Shell.Open(shell: "/bin/sh" args: [] env: {OTTER_TEST_VALUE: "from env" TERM: "xterm"}) = s
"echo $OTTER_TEST_VALUE / $TERM" | Shell.Exec(s) = a
{a: a}"#,
  );
  assert_eq!(completed(&value, "a"), (0, "from env / xterm".to_string()));
  let message = fails(
    r#"Shell.Open(shell: "/nonexistent/shell")"#,
    Services::default(),
  );
  assert!(message.contains("/nonexistent/shell"), "{message}");
}

#[test]
fn compose_errors_are_structured() {
  let errors = |text: &str| {
    otter_lang::check_with(
      Source::new("t.otr", text),
      &catalog(),
      &HashMap::new(),
      &MemoryFiles::default(),
    )
    .diagnostics
  };
  let cases = [
    (
      "Shell.Open = s\nShell.WaitFor(s \"(unclosed\")",
      "invalid-argument-value",
      "pattern",
    ),
    (
      "1 = s\n\"x\" | Shell.Exec(s)",
      "wrong-variable-type",
      "session",
    ),
    ("Shell.Open(rows: 0)", "invalid-argument-value", "rows"),
    ("Shell.Open(cols: 70000)", "invalid-argument-value", "cols"),
    (
      "Shell.Open = s\n\"x\" | Shell.Exec(s timeout: -1)",
      "invalid-argument-value",
      "timeout",
    ),
    (
      "Shell.Open = s\n\"x\" | Shell.Exec(s interactive-timeout: 0)",
      "invalid-argument-value",
      "interactive-timeout",
    ),
    (
      "Shell.Open = s\nShell.Read(s timeout: -0.5)",
      "invalid-argument-value",
      "timeout",
    ),
    (
      "Shell.Open(timeout: 0.0)",
      "invalid-argument-value",
      "timeout",
    ),
    ("Shell.Open(env: {A: 1})", "invalid-argument-value", "env"),
    ("Shell.Open(args: [1])", "invalid-argument-value", "args"),
    (
      "Shell.Open = s\nShell.Resize(s rows: 0 cols: 10)",
      "invalid-argument-value",
      "rows",
    ),
  ];
  for (text, code, param) in cases {
    let d = errors(text);
    assert_eq!(d.len(), 1, "{text}: {d:?}");
    assert_eq!(d[0].code, code, "{text}: {d:?}");
    assert_eq!(d[0].param.as_deref(), Some(param), "{text}: {d:?}");
  }
  // Exec takes a String.
  let d = errors("Shell.Open = s\n1 | Shell.Exec(s)");
  assert_eq!(d.len(), 1, "{d:?}");
  // Valid programs check clean.
  for text in [
    "Shell.Open = s\n\"ls\" | Shell.Exec(s) = r\nr.output",
    "Shell.Open = s\n2.5 = t\n\"ls\" | Shell.Exec(s timeout: t)",
    "Shell.Open = s\n\"x+\" = p\nShell.WaitFor(s p)",
    "Shell.Open = s\nShell.Read(s timeout: 0)",
    "Shell.Open = s\nShell.IsAlive(s)",
  ] {
    assert_eq!(errors(text), vec![], "{text}");
  }
}

fn open_local(shell: &str) -> ShellSession {
  let transport = PtyTransport::spawn(&PtyCommand {
    program: shell.into(),
    args: Dialect::of_shell(shell)
      .default_args()
      .iter()
      .map(|s| s.to_string())
      .collect(),
    cwd: None,
    env: vec![("TERM".into(), "dumb".into())],
    rows: 24,
    cols: 80,
    sandbox: None,
  })
  .unwrap();
  ShellSession::start(
    Arc::new(transport),
    Dialect::of_shell(shell),
    Duration::from_secs(10),
    DEFAULT_BUFFER_LIMIT,
    &|| false,
  )
  .unwrap()
}

const TIMING: Timing = Timing {
  timeout: Duration::from_secs(20),
  quiet: Duration::from_secs(5),
};

#[test]
fn commands_are_fast_and_serialized() {
  let session = Arc::new(open_local("bash"));
  // Event-driven: a round trip costs milliseconds, not fixed sleeps.
  let started = Instant::now();
  for i in 0..50 {
    let reply = session
      .exec(&format!("echo {i}"), TIMING, false, &|| false)
      .unwrap();
    assert_eq!(reply.state, ReplyState::Completed);
    assert_eq!(reply.output, i.to_string());
  }
  // Generous: a loaded CI runner is slow, but fixed sleeps would cost
  // hundreds of milliseconds per command.
  let per_command = started.elapsed() / 50;
  assert!(per_command < Duration::from_millis(500), "{per_command:?}");

  // Commands from several threads never interleave.
  let threads: Vec<_> = (0..4)
    .map(|t| {
      let session = Arc::clone(&session);
      std::thread::spawn(move || {
        for i in 0..10 {
          let reply = session
            .exec(
              &format!("echo t{t}-{i}; (exit {i})"),
              TIMING,
              false,
              &|| false,
            )
            .unwrap();
          assert_eq!(reply.output, format!("t{t}-{i}"));
          assert_eq!(reply.exit_code, i);
        }
      })
    })
    .collect();
  for t in threads {
    t.join().unwrap();
  }
}

#[test]
fn large_output_keeps_the_tail() {
  let session = open_local("bash");
  let reply = session
    .exec("seq 1 100000", TIMING, false, &|| false)
    .unwrap();
  assert_eq!(reply.state, ReplyState::Completed);
  assert_eq!(reply.exit_code, 0);
  assert!(reply.output.starts_with("[... output truncated ...]\n"));
  assert!(
    reply.output.ends_with("\n99999\n100000"),
    "{}",
    &reply.output[reply.output.len() - 40..]
  );
  assert!(reply.output.len() <= DEFAULT_BUFFER_LIMIT + 64);
  // Lines are whole after the notice.
  let first = reply.output.lines().nth(1).unwrap();
  assert!(first.parse::<u32>().is_ok(), "{first:?}");
  // The session works afterwards.
  let reply = session.exec("echo ok", TIMING, false, &|| false).unwrap();
  assert_eq!(reply.output, "ok");
  session.close();
  session.close();
  assert!(!session.is_alive());
}

#[test]
fn exec_refuses_line_breaks_and_runs_joined_statements() {
  for input in [
    r#""echo first\necho second""#,
    r#""echo first\recho second""#,
  ] {
    let message = fails(
      &format!("Shell.Open = s\n{input} | Shell.Exec(s)"),
      Services::default(),
    );
    assert!(
      message.contains("Shell.Exec runs one command line"),
      "{input}: {message}"
    );
  }
  let session = open_local("bash");
  let err = session
    .exec("echo first\necho second", TIMING, false, &|| false)
    .unwrap_err();
  assert!(err.contains("one command line"), "{err}");
  let reply = session
    .exec("echo first; echo second; (exit 5)", TIMING, false, &|| {
      false
    })
    .unwrap();
  assert_eq!(
    (reply.state, reply.exit_code, reply.output.as_str()),
    (ReplyState::Completed, 5, "first\nsecond")
  );
  let reply = session
    .exec("true && echo both && (exit 6)", TIMING, false, &|| false)
    .unwrap();
  assert_eq!((reply.exit_code, reply.output.as_str()), (6, "both"));
}

/// An 8 KiB command line, longer than a canonical terminal line (1024 bytes
/// on macOS, 4095 on Linux), runs whole, in every shell at hand.
#[test]
fn long_command_lines_are_not_truncated() {
  let long = "x".repeat(8192);
  let mut shells = vec!["Shell.Open".to_string()];
  for shell in ["/bin/sh", "/usr/bin/zsh", "/bin/zsh", "/usr/bin/dash"] {
    if Path::new(shell).exists() {
      shells.push(format!(r#"Shell.Open(shell: "{shell}")"#));
    }
  }
  for open in shells {
    let value = run(&format!(
      r#"{open} = s
"X={long}; echo ${{#X}} END; printf '%s' \"$X\" | wc -c" | Shell.Exec(s) = a
"echo after" | Shell.Exec(s) = b
{{a: a b: b}}"#
    ));
    let (code, output) = completed(&value, "a");
    assert_eq!(code, 0, "{open}");
    let lines: Vec<&str> = output.lines().map(str::trim).collect();
    assert_eq!(lines, ["8192 END", "8192"], "{open}");
    assert_eq!(completed(&value, "b"), (0, "after".to_string()), "{open}");
  }
}

#[test]
fn open_without_cwd_starts_in_the_current_directory_not_home() {
  let home = TempDir::new("home");
  let cwd = std::env::current_dir().unwrap();
  let value = run(&format!(
    r#"Shell.Open(env: {{HOME: "{home}"}}) = s
"pwd" | Shell.Exec(s) = a
"echo $HOME" | Shell.Exec(s) = b
{{a: a b: b}}"#,
    home = home.str()
  ));
  assert_eq!(completed(&value, "b"), (0, home.str().to_string()));
  let (code, pwd) = completed(&value, "a");
  assert_eq!(code, 0);
  assert_eq!(
    std::fs::canonicalize(&pwd).unwrap(),
    std::fs::canonicalize(&cwd).unwrap()
  );
  // The API without a directory does the same.
  let transport = PtyTransport::spawn(&PtyCommand {
    program: "/bin/sh".into(),
    args: Vec::new(),
    cwd: None,
    env: vec![("HOME".into(), home.str().into())],
    rows: 24,
    cols: 80,
    sandbox: None,
  })
  .unwrap();
  let session = ShellSession::start(
    Arc::new(transport),
    Dialect::Posix,
    Duration::from_secs(10),
    DEFAULT_BUFFER_LIMIT,
    &|| false,
  )
  .unwrap();
  let reply = session.exec("pwd", TIMING, false, &|| false).unwrap();
  assert_eq!(
    std::fs::canonicalize(&reply.output).unwrap(),
    std::fs::canonicalize(&cwd).unwrap()
  );
}

#[test]
fn a_prompt_prefix_does_not_leak_into_output() {
  for open in ["Shell.Open", r#"Shell.Open(shell: "/bin/sh")"#] {
    let value = run(&format!(
      r#"{open} = s
"PS1=\"(venv) $PS1\"" | Shell.Exec(s) = a
"echo hi" | Shell.Exec(s) = b
"printf 'no newline'" | Shell.Exec(s) = c
"(exit 2)" | Shell.Exec(s) = d
"echo $VIRTUAL_ENV_DISABLE_PROMPT $CONDA_CHANGEPS1" | Shell.Exec(s) = e
{{a: a b: b c: c d: d e: e}}"#
    ));
    assert_eq!(completed(&value, "a"), (0, String::new()), "{open}");
    assert_eq!(completed(&value, "b"), (0, "hi".to_string()), "{open}");
    assert_eq!(
      completed(&value, "c"),
      (0, "no newline".to_string()),
      "{open}"
    );
    assert_eq!(completed(&value, "d"), (2, String::new()), "{open}");
    assert_eq!(completed(&value, "e"), (0, "1 false".to_string()), "{open}");
  }
}

#[test]
fn a_shell_that_exits_with_a_job_holding_the_terminal_is_seen_gone() {
  let dir = TempDir::new("exit-job");
  let pid_file = dir.path().join("job");
  let started = Instant::now();
  let value = run(&format!(
    r#"Shell.Open = s
"sleep 30 & echo $! > {pid}; exit 3" | Shell.Exec(s interactive-timeout: 20) = a
Shell.IsAlive(s) = alive
{{a: a alive: alive}}"#,
    pid = pid_file.display()
  ));
  let job = read_pid(&pid_file);
  // SAFETY: ending the job the test started.
  unsafe {
    libc::kill(job, libc::SIGKILL);
  }
  assert_eq!(completed(&value, "a").0, 3);
  assert_eq!(field(&value, "alive"), &Var::Bool(false));
  assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
fn input_a_program_prints_back_is_kept() {
  // Echo is off: `cat` printing `hello` is output, not an echo to drop.
  let value = run(
    r#"Shell.Open = s
"cat" | Shell.Exec(s interactive-timeout: 0.3) = a
"hello" | Shell.Send(s interactive-timeout: 0.3) = b
"echo next" | Shell.Exec(s) = c
{a: a b: b c: c}"#,
  );
  assert_eq!(reply(&value, "a").0, "interactive");
  assert_eq!(reply(&value, "b"), ("interactive", -1, "hello"));
  assert_eq!(completed(&value, "c"), (0, "next".to_string()));
}

#[test]
fn send_recovers_a_quiet_command_that_completed_later() {
  // Resumed with empty input: the real exit code, not -1.
  let value = run(
    r#"Shell.Open = s
"sleep 1; echo slept; (exit 4)" | Shell.Exec(s interactive-timeout: 0.3) = a
"" | Shell.Send(s newline: false interactive-timeout: 20) = b
"echo after" | Shell.Exec(s) = c
{a: a b: b c: c}"#,
  );
  assert_eq!(reply(&value, "a"), ("interactive", -1, ""));
  assert_eq!(completed(&value, "b"), (4, "slept".to_string()));
  assert_eq!(completed(&value, "c"), (0, "after".to_string()));

  // A late answer to a command that already completed is not run as a
  // command at the prompt.
  let dir = TempDir::new("late-send");
  let stray = dir.path().join("stray");
  let session = open_local("bash");
  let quick = Timing {
    timeout: Duration::from_secs(20),
    quiet: Duration::from_millis(200),
  };
  let reply = session
    .exec("sleep 0.4; echo done; (exit 7)", quick, false, &|| false)
    .unwrap();
  assert_eq!(reply.state, ReplyState::Interactive);
  std::thread::sleep(Duration::from_millis(1500));
  let reply = session
    .send(
      &format!("touch {}", stray.display()),
      true,
      TIMING,
      false,
      &|| false,
    )
    .unwrap();
  assert_eq!(
    (reply.state, reply.exit_code, reply.output.as_str()),
    (ReplyState::Completed, 7, "done")
  );
  let reply = session.exec("echo ok", TIMING, false, &|| false).unwrap();
  assert_eq!(reply.output, "ok");
  assert!(!stray.exists(), "the late answer ran as a command");
}

#[test]
fn write_waits_for_a_command_in_progress() {
  let session = Arc::new(open_local("bash"));
  let exec = {
    let session = Arc::clone(&session);
    std::thread::spawn(move || {
      let reply = session
        .exec("sleep 0.5; echo a", TIMING, false, &|| false)
        .unwrap();
      (reply, Instant::now())
    })
  };
  std::thread::sleep(Duration::from_millis(100));
  session.write(b"echo b\n", &|| false).unwrap();
  let written = Instant::now();
  let (reply, done) = exec.join().unwrap();
  assert!(written >= done, "the write landed inside the command");
  assert_eq!(
    (reply.state, reply.exit_code, reply.output.as_str()),
    (ReplyState::Completed, 0, "a")
  );
  let read = session
    .read(Duration::from_secs(5), false, &|| false)
    .unwrap();
  assert!(read.contains('b'), "{read:?}");
  assert!(!read.contains("__OTTER"), "{read:?}");
  // A cancelled write waiting for the lock gives up.
  let exec = {
    let session = Arc::clone(&session);
    std::thread::spawn(move || session.exec("sleep 1", TIMING, false, &|| false))
  };
  std::thread::sleep(Duration::from_millis(100));
  let started = Instant::now();
  let until = started + Duration::from_millis(100);
  let err = session
    .write(b"echo c\n", &|| Instant::now() >= until)
    .unwrap_err();
  assert_eq!(err, "cancelled");
  assert!(started.elapsed() < Duration::from_millis(900));
  assert_eq!(exec.join().unwrap().unwrap().exit_code, 0);
}

#[test]
fn xtrace_does_not_break_the_exit_code() {
  // Under `set -x` the shell traces the probe's own command first; its
  // `%d` is not the status.
  for shell in ["bash", "/bin/sh"] {
    let session = open_local(shell);
    let reply = session.exec("set -x", TIMING, false, &|| false).unwrap();
    assert_eq!((reply.state, reply.exit_code), (ReplyState::Completed, 0));
    let reply = session.exec("echo hi", TIMING, false, &|| false).unwrap();
    assert_eq!(
      (reply.state, reply.exit_code),
      (ReplyState::Completed, 0),
      "{shell}: {reply:?}"
    );
    assert!(reply.output.ends_with("hi"), "{shell}: {reply:?}");
    assert!(!reply.output.contains("__OTTER"), "{shell}: {reply:?}");
    let reply = session.exec("(exit 3)", TIMING, false, &|| false).unwrap();
    assert_eq!(
      (reply.state, reply.exit_code),
      (ReplyState::Completed, 3),
      "{shell}: {reply:?}"
    );
    let reply = session.exec("false", TIMING, false, &|| false).unwrap();
    assert_eq!(reply.exit_code, 1, "{shell}: {reply:?}");
    let reply = session
      .exec("set +x; echo off", TIMING, false, &|| false)
      .unwrap();
    assert_eq!(reply.exit_code, 0, "{shell}: {reply:?}");
    assert!(reply.output.ends_with("off"), "{shell}: {reply:?}");
  }
}

#[test]
fn the_prompt_printed_by_a_command_is_not_its_end() {
  let session = open_local("bash");
  // The marker in the middle of the output, with more to come after a
  // pause: the command is not complete until the real prompt.
  let reply = session
    .exec(
      r#"echo "$PS1"; sleep 0.3; echo after"#,
      TIMING,
      false,
      &|| false,
    )
    .unwrap();
  assert_eq!(
    (reply.state, reply.exit_code),
    (ReplyState::Completed, 0),
    "{reply:?}"
  );
  assert!(reply.output.ends_with("after"), "{reply:?}");
  assert!(!reply.output.contains("__OTTER"), "{reply:?}");
  let reply = session
    .exec(
      r#"printf '%s\n' "$PS1" "$PS1"; (exit 5)"#,
      TIMING,
      false,
      &|| false,
    )
    .unwrap();
  assert_eq!(
    (reply.state, reply.exit_code),
    (ReplyState::Completed, 5),
    "{reply:?}"
  );
  // The session still works.
  let reply = session.exec("echo next", TIMING, false, &|| false).unwrap();
  assert_eq!(
    (reply.state, reply.exit_code, reply.output.as_str()),
    (ReplyState::Completed, 0, "next")
  );
}

#[test]
fn write_after_a_finished_interactive_command_is_not_taken_for_it() {
  let session = open_local("bash");
  let quick = Timing {
    timeout: Duration::from_secs(20),
    quiet: Duration::from_millis(150),
  };
  let reply = session
    .exec("sleep 0.4; echo first", quick, false, &|| false)
    .unwrap();
  assert_eq!(reply.state, ReplyState::Interactive);
  // It completes on its own meanwhile.
  std::thread::sleep(Duration::from_millis(1000));
  session
    .write(b"sleep 0.2; echo from-write\n", &|| false)
    .unwrap();
  let reply = session.exec("echo next", TIMING, false, &|| false).unwrap();
  assert_eq!(
    (reply.state, reply.exit_code, reply.output.as_str()),
    (ReplyState::Completed, 0, "next")
  );
  let reply = session
    .exec("echo again", TIMING, false, &|| false)
    .unwrap();
  assert_eq!(reply.output, "again");
}

#[test]
fn timeouts_out_of_range_are_refused() {
  let errors = |text: &str| {
    otter_lang::check_with(
      Source::new("t.otr", text),
      &catalog(),
      &HashMap::new(),
      &MemoryFiles::default(),
    )
    .diagnostics
  };
  for text in [
    "Shell.Open = s\n\"x\" | Shell.Exec(s timeout: 1e300)",
    "Shell.Open = s\n\"x\" | Shell.Exec(s timeout: 1e-12)",
    "Shell.Open = s\n\"x\" | Shell.Send(s interactive-timeout: 1e-12)",
    "Shell.Open = s\nShell.WaitFor(s \"x\" timeout: 1e300)",
    "Shell.Open = s\nShell.Read(s timeout: 1e300)",
    "Shell.Open(timeout: 1e-12)",
  ] {
    let d = errors(text);
    assert_eq!(d.len(), 1, "{text}: {d:?}");
    assert_eq!(d[0].code, "invalid-argument-value", "{text}: {d:?}");
  }
  // Variables are checked when the shard runs.
  for (value, expect) in [("1e300", "too large"), ("1e-12", "too small")] {
    let message = fails(
      &format!("Shell.Open = s\n{value} = t\n\"x\" | Shell.Exec(s timeout: t)"),
      Services::default(),
    );
    assert!(
      message.contains("timeout") && message.contains(expect),
      "{message}"
    );
  }
  // Read accepts 0 but not a negative or huge variable.
  let message = fails(
    "Shell.Open = s\n1e300 = t\nShell.Read(s timeout: t)",
    Services::default(),
  );
  assert!(message.contains("too large"), "{message}");
  // The API checks the deadline too.
  let session = open_local("/bin/sh");
  let huge = Timing {
    timeout: Duration::MAX,
    quiet: Duration::from_secs(1),
  };
  let err = session.exec("true", huge, false, &|| false).unwrap_err();
  assert!(err.contains("too large"), "{err}");
}

/// A transport for the protocol without a shell: answers the marker prompt,
/// hands out queued output, and can stall writes (a shell reading nothing)
/// or close slowly.
#[derive(Default)]
struct Fake {
  out: std::sync::Mutex<std::collections::VecDeque<Vec<u8>>>,
  closed: std::sync::atomic::AtomicBool,
  stall: std::sync::atomic::AtomicBool,
  close_delay: Duration,
  /// The session's id, from the line that sets the prompt.
  id: std::sync::Mutex<String>,
}

impl Fake {
  fn push(&self, bytes: &[u8]) {
    self.out.lock().unwrap().push_back(bytes.to_vec());
  }
}

impl ShellTransport for Fake {
  fn read_into(&self, buf: &mut [u8]) -> ReadOutcome {
    if self.closed.load(Ordering::Acquire) {
      return ReadOutcome::Ended;
    }
    // Popped first: the queue's lock is not held while sleeping.
    let next = self.out.lock().unwrap().pop_front();
    match next {
      Some(chunk) => {
        buf[..chunk.len()].copy_from_slice(&chunk);
        ReadOutcome::Data(chunk.len())
      }
      None => {
        std::thread::sleep(Duration::from_millis(2));
        ReadOutcome::Retry
      }
    }
  }

  fn write_all(&self, data: &[u8], cancelled: &dyn Fn() -> bool) -> Result<(), TransportError> {
    if self.closed.load(Ordering::Acquire) {
      return Err(TransportError::Closed);
    }
    let text = String::from_utf8_lossy(data);
    if let Some(at) = text.find("PS1='__OTTER_''P_") {
      let rest = &text[at + "PS1='__OTTER_''P_".len()..];
      let id = &rest[..rest.find("__'").unwrap()];
      *self.id.lock().unwrap() = id.to_string();
      self.push(format!("__OTTER_P_{id}__").as_bytes());
      return Ok(());
    }
    while self.stall.load(Ordering::Acquire) {
      if self.closed.load(Ordering::Acquire) {
        return Err(TransportError::Closed);
      }
      if cancelled() {
        return Err(TransportError::Cancelled);
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
  }

  fn resize(&self, _: u16, _: u16) -> Result<(), String> {
    Ok(())
  }

  fn close(&self) {
    std::thread::sleep(self.close_delay);
    self.closed.store(true, Ordering::Release);
  }

  fn poll_interval_ms(&self) -> u64 {
    0
  }
}

fn open_fake(fake: &Arc<Fake>) -> ShellSession {
  let transport: Arc<dyn ShellTransport> = fake.clone();
  ShellSession::start(
    transport,
    Dialect::Bash,
    Duration::from_secs(10),
    DEFAULT_BUFFER_LIMIT,
    &|| false,
  )
  .unwrap()
}

#[test]
fn a_stalled_terminal_never_pins_exec_write_or_close() {
  let fake = Arc::new(Fake::default());
  let session = Arc::new(open_fake(&fake));
  fake.stall.store(true, Ordering::Release);
  // Exec, cancelled while its line cannot be written.
  let started = Instant::now();
  let until = started + Duration::from_millis(150);
  let err = session
    .exec("echo x", TIMING, false, &|| Instant::now() >= until)
    .unwrap_err();
  assert_eq!(err, "cancelled");
  assert!(
    started.elapsed() < Duration::from_secs(2),
    "{:?}",
    started.elapsed()
  );
  // Write, cancelled the same way.
  let started = Instant::now();
  let until = started + Duration::from_millis(150);
  let err = session
    .write(b"x", &|| Instant::now() >= until)
    .unwrap_err();
  assert_eq!(err, "cancelled");
  assert!(started.elapsed() < Duration::from_secs(2));
  // Close while a write is stuck: both return at once.
  let writer = {
    let session = Arc::clone(&session);
    std::thread::spawn(move || session.write(b"stuck", &|| false))
  };
  std::thread::sleep(Duration::from_millis(100));
  let started = Instant::now();
  session.close();
  assert!(started.elapsed() < Duration::from_secs(1));
  assert!(writer.join().unwrap().is_err());
  assert!(started.elapsed() < Duration::from_secs(2));
  assert!(!session.is_alive());
}

#[test]
fn a_stalled_terminal_obeys_the_timeout() {
  let fake = Arc::new(Fake::default());
  let session = open_fake(&fake);
  fake.stall.store(true, Ordering::Release);
  let short = Timing {
    timeout: Duration::from_millis(300),
    quiet: Duration::from_secs(5),
  };
  // Not cancelled: the timeout alone ends the stalled write.
  let started = Instant::now();
  let reply = session.exec("echo x", short, false, &|| false).unwrap();
  assert_eq!((reply.state, reply.exit_code), (ReplyState::Timeout, -1));
  assert!(
    started.elapsed() < Duration::from_secs(2),
    "{:?}",
    started.elapsed()
  );
  let started = Instant::now();
  let reply = session
    .send("answer", true, short, false, &|| false)
    .unwrap();
  assert_eq!((reply.state, reply.exit_code), (ReplyState::Timeout, -1));
  assert!(
    started.elapsed() < Duration::from_secs(2),
    "{:?}",
    started.elapsed()
  );
  session.close();

  // The probe, typed once the prompt shows, is bounded too (by the
  // timeout, plus the short grace a completed command's probe gets).
  let fake = Arc::new(Fake::default());
  let session = open_fake(&fake);
  let prompt = {
    let fake = Arc::clone(&fake);
    std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(100));
      fake.stall.store(true, Ordering::Release);
      let id = fake.id.lock().unwrap().clone();
      fake.push(format!("y\r\n__OTTER_P_{id}__").as_bytes());
    })
  };
  let started = Instant::now();
  let reply = session.exec("echo y", short, false, &|| false).unwrap();
  prompt.join().unwrap();
  assert_eq!((reply.state, reply.exit_code), (ReplyState::Timeout, -1));
  assert!(reply.output.starts_with('y'), "{reply:?}");
  assert!(
    started.elapsed() < Duration::from_secs(3),
    "{:?}",
    started.elapsed()
  );
  session.close();
}

#[test]
fn dropping_a_session_does_not_block_the_dropping_thread() {
  let fake = Arc::new(Fake {
    close_delay: Duration::from_millis(1500),
    ..Fake::default()
  });
  let session = open_fake(&fake);
  let started = Instant::now();
  drop(session);
  assert!(
    started.elapsed() < Duration::from_millis(500),
    "{:?}",
    started.elapsed()
  );
  // The teardown runs in the background, tracked for hosts that exit.
  assert!(otter_shell::wait_for_cleanup(Duration::from_secs(10)));
  assert!(fake.closed.load(Ordering::Acquire));
}

#[test]
fn read_holds_back_cut_characters_and_escapes() {
  let fake = Arc::new(Fake::default());
  let session = open_fake(&fake);
  let read = |wait_ms: u64| {
    session
      .read(Duration::from_millis(wait_ms), false, &|| false)
      .unwrap()
  };
  fake.push(b"caf\xc3");
  assert_eq!(read(2000), "caf");
  fake.push(b"\xa9 \x1b[1");
  assert_eq!(read(2000), "é ");
  fake.push(b";31mbold\x1b[0m");
  assert_eq!(read(2000), "bold");
  fake.push(b"\x1b]0;tit");
  assert_eq!(read(200), "");
  fake.push(b"le\x07done \xe2\x9c");
  assert_eq!(read(2000), "done ");
  fake.push(b"\x93");
  assert_eq!(read(2000), "✓");
  // Raw keeps escapes but still never splits a character.
  fake.push(b"\x1b[1mx\xc3");
  assert_eq!(
    session
      .read(Duration::from_secs(2), true, &|| false)
      .unwrap(),
    "\x1b[1mx"
  );
  // Once the channel ends, the rest is flushed.
  fake.closed.store(true, Ordering::Release);
  let deadline = Instant::now() + Duration::from_secs(5);
  while session.is_alive() && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(5));
  }
  assert_eq!(
    session.read(Duration::ZERO, true, &|| false).unwrap(),
    "\u{fffd}"
  );
}
