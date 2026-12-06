//! `Process.*` through Otter scripts: stdin, arguments, working
//! directories under `FsAccess`, environments, exit statuses, `full`,
//! `bytes`, `stream`, timeouts and cancellation (the whole process group
//! killed), large pipes, `Process.Env`, `Process.Cwd`, `Process.Which`, and
//! compose diagnostics. Unix only: the commands are POSIX ones.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use otter_core::fs_access::FsAccess;
use otter_core::service::Services;
use otter_core::{Arg, Catalog, Error, Mesh, Outcome, ParamValue, ShardDef, Type, Var, WireDef};
use otter_lang::{Program, Session, Source};
use otter_shell::process;

fn catalog() -> Catalog {
  Catalog::new(&[otter_core::shards::CATALOG, process::CATALOG]).unwrap()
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

/// Runs `text` (with `@dir` defined when given): the root wire's outcome.
fn run(text: &str) -> Outcome {
  let program = match Program::load(Source::new("t.otr", text), &catalog(), &HashMap::new()) {
    Ok(program) => program,
    Err((_, d)) => panic!("load failed: {d:?}"),
  };
  let report = program
    .run()
    .unwrap_or_else(|d| panic!("run failed: {d:?}"));
  report.outcomes.into_iter().next().unwrap().1.unwrap()
}

fn defines(dir: Option<&TempDir>) -> HashMap<String, String> {
  dir
    .map(|dir| HashMap::from([("dir".to_string(), dir.str().to_string())]))
    .unwrap_or_default()
}

/// A session running `text` with `services`, not yet ticked.
fn session(text: &str, services: Services, dir: Option<&TempDir>) -> Session {
  let mut session = Session::new();
  session.set_services(services);
  if let Err((_, d)) = session.reload(Source::new("t.otr", text), &catalog(), &defines(dir)) {
    panic!("load failed: {d:?}");
  }
  session
}

/// Ticks `session` until its entry finishes (at most `limit`).
fn finish(session: &mut Session, limit: Duration) -> Outcome {
  let deadline = Instant::now() + limit;
  loop {
    if let Some(finished) = session.tick().into_iter().next() {
      return finished.outcome;
    }
    assert!(Instant::now() < deadline, "the program did not finish");
    std::thread::sleep(Duration::from_millis(1));
  }
}

/// Runs `text` with `services` and `@dir`: the entry's outcome.
fn run_with(text: &str, services: Services, dir: Option<&TempDir>) -> Outcome {
  let mut session = session(text, services, dir);
  finish(&mut session, Duration::from_secs(60))
}

fn access(access: FsAccess) -> Services {
  let mut services = Services::default();
  services.insert(access);
  services
}

fn completed(outcome: Outcome) -> Var {
  match outcome {
    Outcome::Completed(value) => value,
    other => panic!("{other:?}"),
  }
}

fn failed(outcome: Outcome) -> String {
  match outcome {
    Outcome::Failed(Error::Activation(message)) => message,
    other => panic!("{other:?}"),
  }
}

fn text(value: &Var) -> &str {
  value
    .as_str()
    .unwrap_or_else(|| panic!("not a String: {value:?}"))
}

fn field<'a>(value: &'a Var, key: &str) -> &'a Var {
  value.as_table().unwrap().get(key).unwrap()
}

/// The compose diagnostics of `text`: (code, message, param).
fn problems(text: &str) -> Vec<(String, String, Option<String>)> {
  otter_lang::check(Source::new("t.otr", text), &catalog(), &HashMap::new())
    .diagnostics
    .into_iter()
    .map(|d| (d.code.to_string(), d.message, d.param))
    .collect()
}

fn has_problem(text: &str, code: &str, needle: &str) {
  let found = problems(text);
  assert!(
    found
      .iter()
      .any(|(c, m, _)| c == code && m.contains(needle)),
    "{text}: expected {code} with {needle:?}, got {found:?}"
  );
}

/// Whether any process is left in process group `pgid`.
fn group_alive(pgid: i32) -> bool {
  // SAFETY: signal 0 only checks that the group exists; no memory involved.
  unsafe { libc::kill(-pgid, 0) == 0 }
}

/// Waits up to 5 s for process group `pgid` to be gone.
fn assert_group_gone(pgid: i32) {
  let deadline = Instant::now() + Duration::from_secs(5);
  while group_alive(pgid) && Instant::now() < deadline {
    std::thread::sleep(Duration::from_millis(10));
  }
  assert!(!group_alive(pgid), "process group {pgid} survived");
}

/// The pid a script wrote into `path`, once it is there.
fn read_pid(path: &Path, session: &mut Session) -> i32 {
  let deadline = Instant::now() + Duration::from_secs(10);
  loop {
    if let Ok(text) = std::fs::read_to_string(path)
      && let Ok(pid) = text.trim().parse()
    {
      return pid;
    }
    assert!(session.tick().is_empty(), "finished before writing its pid");
    assert!(Instant::now() < deadline, "no pid written to {path:?}");
    std::thread::sleep(Duration::from_millis(5));
  }
}

// --- Process.Run ---

#[test]
fn run_takes_none_string_or_bytes_as_stdin() {
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Run("echo" args: ["hello" "world"])"#
    ))),
    "hello world\n"
  );
  // No input: stdin is /dev/null, so `cat` ends at once.
  assert_eq!(text(&completed(run(r#"none | Process.Run("cat")"#))), "");
  assert_eq!(
    text(&completed(run(r#""from stdin" | Process.Run("cat")"#))),
    "from stdin"
  );
  let value = completed(run(
    r#""raw" | StringToBytes | Process.Run("cat" bytes: true)"#,
  ));
  assert_eq!(value.as_bytes(), Some(&b"raw"[..]));
  // Bytes in, a String out.
  assert_eq!(
    text(&completed(run(
      r#""wc" | StringToBytes | Process.Run("wc" args: ["-c"])"#
    )))
    .trim(),
    "2"
  );
}

#[test]
fn run_reads_executable_and_args_from_variables() {
  let value = completed(run(
    r#"["-n" "no newline"] = list
    "echo" = exe
    none | Process.Run(exe args: list)"#,
  ));
  assert_eq!(text(&value), "no newline");
  // Arguments are passed as they are: no shell splits or expands them.
  let value = completed(run(
    r#"none | Process.Run("printf" args: ["%s|" "a b" "$HOME" "*"])"#,
  ));
  assert_eq!(text(&value), "a b|$HOME|*|");
  // A missing program is a clear failure.
  let message = failed(run(r#"none | Process.Run("otter-no-such-program-xyz")"#));
  assert!(
    message.starts_with("Process.Run: otter-no-such-program-xyz: failed to start"),
    "{message}"
  );
}

#[test]
fn run_working_directories_follow_fs_access() {
  let dir = TempDir::new("cwd");
  std::fs::create_dir(dir.path().join("sub")).unwrap();
  std::fs::write(dir.path().join("file.txt"), "x").unwrap();
  let root = dir.str();
  let sub = format!("{root}/sub");

  // Literal and variable cwd, unrestricted.
  let value = completed(run_with(
    r#"none | Process.Run("pwd" cwd: @dir)"#,
    Services::default(),
    Some(&dir),
  ));
  assert_eq!(text(&value), format!("{root}\n"));
  let value = completed(run_with(
    r#"[@dir "/sub"] | String.Join = where
    none | Process.Run("pwd" cwd: where)"#,
    Services::default(),
    Some(&dir),
  ));
  assert_eq!(text(&value), format!("{sub}\n"));
  // Without cwd, unrestricted: the process's own working directory.
  let here = std::env::current_dir().unwrap();
  let value = completed(run(r#"none | Process.Run("pwd")"#));
  assert_eq!(text(&value), format!("{}\n", here.display()));
  // A cwd that is a file, or missing, fails before anything runs.
  let message = failed(run_with(
    r#"[@dir "/file.txt"] | String.Join = f
    none | Process.Run("pwd" cwd: f)"#,
    Services::default(),
    Some(&dir),
  ));
  assert!(message.contains("not a directory"), "{message}");
  let message = failed(run(
    r#"none | Process.Run("pwd" cwd: "/otter-no-such-dir")"#,
  ));
  assert!(message.contains("cwd /otter-no-such-dir"), "{message}");

  // Confined: the root by default, relative paths against it, nothing
  // outside it.
  let within = || access(FsAccess::within(dir.path()).unwrap());
  let value = completed(run_with(r#"none | Process.Run("pwd")"#, within(), None));
  assert_eq!(text(&value), format!("{root}\n"));
  let value = completed(run_with(
    r#"none | Process.Run("pwd" cwd: "sub")"#,
    within(),
    None,
  ));
  assert_eq!(text(&value), format!("{sub}\n"));
  let message = failed(run_with(
    r#"none | Process.Run("pwd" cwd: "/")"#,
    within(),
    None,
  ));
  assert!(
    message.contains("outside the allowed directory"),
    "{message}"
  );
  let message = failed(run_with(
    r#"none | Process.Run("pwd" cwd: "..")"#,
    within(),
    None,
  ));
  assert!(
    message.contains("outside the allowed directory"),
    "{message}"
  );

  // Denied: no working directory at all.
  let denied = || access(FsAccess::denied());
  let message = failed(run_with(r#"none | Process.Run("pwd")"#, denied(), None));
  assert!(message.contains("file access is denied"), "{message}");
  let message = failed(run_with(r#"none | Process.Shell("pwd")"#, denied(), None));
  assert!(message.contains("file access is denied"), "{message}");
  let message = failed(run_with(
    r#"none | Process.Run("pwd" cwd: @dir)"#,
    denied(),
    Some(&dir),
  ));
  assert!(message.contains("file access is denied"), "{message}");
}

#[test]
fn run_sets_and_clears_the_environment() {
  let value = completed(run(
    r#"none | Process.Shell("echo \"$OTTER_A-$OTTER_B\"" env: {OTTER_A: "one" OTTER_B: "two words"})"#,
  ));
  assert_eq!(text(&value), "one-two words\n");
  // From a variable.
  let value = completed(run(
    r#"{OTTER_V: "var"} = vars
    none | Process.Shell("echo $OTTER_V" env: vars)"#,
  ));
  assert_eq!(text(&value), "var\n");
  // The parent's environment is inherited without clear-env...
  let path = std::env::var("PATH").unwrap();
  let value = completed(run(r#"none | Process.Shell("echo $PATH")"#));
  assert_eq!(text(&value), format!("{path}\n"));
  // ...and dropped with it: only `env` is left. The program is still
  // found through this process's PATH.
  let value = completed(run(
    r#"none | Process.Run("env" clear-env: true env: {ONLY: "1"})"#,
  ));
  assert_eq!(text(&value), "ONLY=1\n");
  let value = completed(run(r#"none | Process.Run("env" clear-env: true)"#));
  assert_eq!(text(&value), "");
  // A variable table is checked at activation.
  let message = failed(run(
    r#"{"A=B": "x"} = bad
    none | Process.Run("env" env: bad)"#,
  ));
  assert!(
    message.contains("invalid environment variable name"),
    "{message}"
  );
}

#[test]
fn run_fails_on_a_non_zero_exit_with_status_and_stderr() {
  let message = failed(run(
    r#"none | Process.Run("sh" args: ["-c" "echo out; echo 'it broke' >&2; exit 7"])"#,
  ));
  assert!(
    message.starts_with("Process.Run: sh: exited with status 7: it broke"),
    "{message}"
  );
  // Long stderr is cut to 1024 characters.
  let message = failed(run(
    r#"none | Process.Run("sh" args: ["-c" "head -c 5000 /dev/zero | tr '\\0' e >&2; exit 1"])"#,
  ));
  assert!(
    message.ends_with(&format!("{}...", "e".repeat(1024))),
    "{message}"
  );
  assert!(message.len() < 1200, "{}", message.len());
  // Killed by a signal.
  let message = failed(run(r#"none | Process.Run("sh" args: ["-c" "kill -9 $$"])"#));
  assert!(message.contains("was killed by signal 9"), "{message}");
  // SIGHUP is signal 1 (`-1` as a status), not "no exit status".
  let message = failed(run(
    r#"none | Process.Run("sh" args: ["-c" "kill -HUP $$"])"#,
  ));
  assert!(message.contains("was killed by signal 1"), "{message}");
}

#[test]
fn full_reports_every_status_as_a_value() {
  let value = completed(run(
    r#"none | Process.Shell("echo out; echo err >&2" full: true)"#,
  ));
  assert_eq!(field(&value, "ok"), &Var::Bool(true));
  assert_eq!(field(&value, "status"), &Var::Int(0));
  assert_eq!(text(field(&value, "stdout")), "out\n");
  assert_eq!(text(field(&value, "stderr")), "err\n");
  let keys: Vec<&str> = value.as_table().unwrap().keys().collect();
  assert_eq!(keys, ["ok", "status", "stderr", "stdout"]);

  let value = completed(run(
    r#"none | Process.Run("sh" args: ["-c" "echo partial; echo bad >&2; exit 5"] full: true)"#,
  ));
  assert_eq!(field(&value, "ok"), &Var::Bool(false));
  assert_eq!(field(&value, "status"), &Var::Int(5));
  assert_eq!(text(field(&value, "stdout")), "partial\n");
  assert_eq!(text(field(&value, "stderr")), "bad\n");

  // A signal is `-signal`.
  let value = completed(run(
    r#"none | Process.Run("sh" args: ["-c" "kill -9 $$"] full: true)"#,
  ));
  assert_eq!(field(&value, "ok"), &Var::Bool(false));
  assert_eq!(field(&value, "status"), &Var::Int(-9));
  let value = completed(run(
    r#"none | Process.Run("sh" args: ["-c" "kill -HUP $$"] full: true)"#,
  ));
  assert_eq!(field(&value, "ok"), &Var::Bool(false));
  assert_eq!(field(&value, "status"), &Var::Int(-1));

  // With bytes, both streams are Bytes.
  let value = completed(run(
    r#"none | Process.Shell("printf 'a\\377'; printf 'b\\376' >&2" full: true bytes: true)"#,
  ));
  assert_eq!(field(&value, "stdout").as_bytes(), Some(&b"a\xff"[..]));
  assert_eq!(field(&value, "stderr").as_bytes(), Some(&b"b\xfe"[..]));
}

#[test]
fn bytes_keep_output_that_is_not_utf8() {
  let value = completed(run(
    r#"none | Process.Shell("printf '\\377\\000\\376'" bytes: true)"#,
  ));
  assert_eq!(value.as_bytes(), Some(&b"\xff\x00\xfe"[..]));
  // As a String, invalid sequences become U+FFFD.
  let value = completed(run(r#"none | Process.Shell("printf 'x\\377y'")"#));
  assert_eq!(text(&value), "x\u{fffd}y");
}

#[test]
fn stream_logs_lines_as_they_arrive() {
  let (outcome, lines) = otter_core::log::capture(|| {
    run(r#"none | Process.Shell("echo one; echo two >&2; printf 'three\r\nfour'" stream: true)"#)
  });
  assert_eq!(text(&completed(outcome)), "one\nthree\r\nfour");
  let mut sorted = lines.clone();
  sorted.sort();
  assert_eq!(sorted, ["four", "one", "three", "two"], "{lines:?}");
  // stdout's lines keep their order.
  let at = |l: &str| lines.iter().position(|x| x == l).unwrap();
  assert!(at("one") < at("three") && at("three") < at("four"));

  // A line is logged while the child still runs: the child prints `early`
  // and then waits until the log sink has seen it (the sink creates the
  // `go` file), so it can only print `late` and end if `early` was logged
  // first. Without streaming it would wait out the timeout.
  let dir = TempDir::new("stream");
  let go = dir.path().join("go");
  let seen = Arc::new(Mutex::new(Vec::<String>::new()));
  let sink = {
    let (go, seen) = (go.clone(), seen.clone());
    otter_core::log::Sink::stream(move |line| {
      if line.text == "early" {
        assert!(!go.exists(), "the child went on before `early` was logged");
        std::fs::write(&go, "").unwrap();
      }
      seen.lock().unwrap().push(line.text);
    })
  };
  let outcome = otter_core::log::with_sink(Some(sink), || {
    run_with(
      r#"none | Process.Shell("echo early; while [ ! -e go ]; do sleep 0.01; done; echo late" cwd: @dir stream: true timeout: 20) | Log"#,
      Services::default(),
      Some(&dir),
    )
  });
  completed(outcome);
  assert_eq!(*seen.lock().unwrap(), ["early", "late", "early\nlate\n"]);
  // Without stream nothing is logged.
  let (outcome, lines) = otter_core::log::capture(|| run(r#"none | Process.Shell("echo quiet")"#));
  completed(outcome);
  assert!(lines.is_empty(), "{lines:?}");
}

#[test]
fn a_timeout_kills_the_whole_process_group_promptly() {
  let dir = TempDir::new("timeout");
  let pidfile = dir.path().join("pid");
  let started = Instant::now();
  let mut s = session(
    r#"none | Process.Shell("echo $$ > pid; sleep 30 | cat" cwd: @dir timeout: 0.5)"#,
    Services::default(),
    Some(&dir),
  );
  let pgid = read_pid(&pidfile, &mut s);
  let message = failed(finish(&mut s, Duration::from_secs(10)));
  assert!(message.contains("timed out after 0.5 s"), "{message}");
  assert!(started.elapsed() < Duration::from_secs(5));
  assert_group_gone(pgid);

  // Process.Run, with an Int timeout from a variable.
  let started = Instant::now();
  let message = failed(run(
    r#"1 = limit
    none | Process.Run("sleep" args: ["30"] timeout: limit)"#,
  ));
  assert!(message.contains("timed out after 1 s"), "{message}");
  assert!(started.elapsed() < Duration::from_secs(5));
  // A variable timeout is checked at activation: not positive, too large
  // for a deadline, or so small it rounds to zero.
  let message = failed(run(
    r#"-1 = limit
    none | Process.Run("true" timeout: limit)"#,
  ));
  assert!(message.contains("timeout must be positive"), "{message}");
  let message = failed(run(
    r#"1e300 = limit
    none | Process.Run("true" timeout: limit)"#,
  ));
  assert!(message.contains("timeout is too large"), "{message}");
  let message = failed(run(
    r#"1e-12 = limit
    none | Process.Shell("true" timeout: limit)"#,
  ));
  assert!(message.contains("timeout is too small"), "{message}");
  // A child that finishes in time is unaffected.
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Run("echo" args: ["ok"] timeout: 10)"#
    ))),
    "ok\n"
  );
}

#[test]
fn cancelling_the_wire_kills_the_child_and_its_pipeline() {
  let dir = TempDir::new("cancel");
  // A pipeline: the shell, `sleep` and `cat` are all in one group.
  let pidfile = dir.path().join("shell.pid");
  let mut s = session(
    r#"none | Process.Shell("echo $$ > shell.pid; sleep 30 | cat" cwd: @dir)"#,
    Services::default(),
    Some(&dir),
  );
  let pgid = read_pid(&pidfile, &mut s);
  assert!(group_alive(pgid));
  let started = Instant::now();
  let finished = s.stop();
  assert!(
    matches!(finished.as_slice(), [f] if matches!(f.outcome, Outcome::Cancelled)),
    "{finished:?}"
  );
  assert_group_gone(pgid);
  assert!(started.elapsed() < Duration::from_secs(5));

  // Process.Run: a direct child.
  let pidfile = dir.path().join("run.pid");
  let mut s = session(
    r#"none | Process.Run("sh" args: ["-c" "echo $$ > run.pid; exec sleep 30"] cwd: @dir)"#,
    Services::default(),
    Some(&dir),
  );
  let pid = read_pid(&pidfile, &mut s);
  drop(s);
  assert_group_gone(pid);
}

/// The state letter of process `pid` in `/proc` (`Z` for a zombie), or
/// `None` once it is gone (reaped).
#[cfg(target_os = "linux")]
fn proc_state(pid: i32) -> Option<char> {
  let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
  // `pid (comm) S ...`: the state follows the last `)`.
  stat[stat.rfind(')')? + 1..].trim_start().chars().next()
}

/// The leader exits at once while a grandchild that left its process group
/// (`setsid`) holds stdout open: the shard keeps waiting on the pipe, the
/// leader stays unreaped (a zombie, so its process group id cannot be
/// reused) until the timeout kills the group and reaps it, and the child is
/// tracked for `wait_for_cleanup` until then.
#[cfg(target_os = "linux")]
#[test]
fn a_timeout_after_the_leader_exits_signals_only_its_unreaped_group() {
  let dir = TempDir::new("setsid");
  let (pidfile, gpidfile) = (dir.path().join("pid"), dir.path().join("gpid"));
  let started = Instant::now();
  let mut s = session(
    r#"none | Process.Shell("setsid sh -c 'echo $$ > gpid; exec sleep 30' & echo $$ > pid; exit 0" cwd: @dir timeout: 1.5)"#,
    Services::default(),
    Some(&dir),
  );
  let leader = read_pid(&pidfile, &mut s);
  // The leader is dead but unreaped while the grandchild holds stdout.
  let deadline = Instant::now() + Duration::from_secs(10);
  while proc_state(leader) != Some('Z') {
    assert!(s.tick().is_empty(), "finished before the timeout");
    assert!(
      Instant::now() < deadline,
      "leader {leader} never became a zombie"
    );
    std::thread::sleep(Duration::from_millis(5));
  }
  let grandchild = read_pid(&gpidfile, &mut s);
  assert!(
    s.tick().is_empty(),
    "the shard must wait while stdout is open"
  );
  // Still unreaped right before the timeout acts.
  assert_eq!(proc_state(leader), Some('Z'));

  let message = failed(finish(&mut s, Duration::from_secs(10)));
  assert!(message.contains("timed out after 1.5 s"), "{message}");
  assert!(started.elapsed() < Duration::from_secs(8));
  // Reaped by the time the shard failed.
  assert_eq!(proc_state(leader), None, "leader {leader} was not reaped");
  assert!(otter_shell::wait_for_cleanup(Duration::from_secs(30)));
  // The grandchild left the group, so it survives; end it here.
  // SAFETY: `kill` with a pid this test started; no memory involved.
  unsafe {
    libc::kill(grandchild, libc::SIGKILL);
  }
}

#[test]
fn max_output_kills_a_runaway_child() {
  let dir = TempDir::new("max-output");
  let started = Instant::now();
  let message = failed(run_with(
    r#"none | Process.Shell("echo $$ > pid; exec yes" cwd: @dir max-output: 100000)"#,
    Services::default(),
    Some(&dir),
  ));
  assert!(
    message.starts_with("Process.Shell: /bin/sh: output exceeded max-output limit (100000 bytes"),
    "{message}"
  );
  assert!(started.elapsed() < Duration::from_secs(5));
  let pid: i32 = std::fs::read_to_string(dir.path().join("pid"))
    .unwrap()
    .trim()
    .parse()
    .unwrap();
  assert_group_gone(pid);

  // The limit counts stdout and stderr together; reaching it exactly is
  // fine.
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Run("printf" args: ["abc"] max-output: 3)"#
    ))),
    "abc"
  );
  let message = failed(run(
    r#"none | Process.Shell("printf ab; printf cd >&2" max-output: 3)"#,
  ));
  assert!(
    message.contains("exceeded max-output limit (3 bytes"),
    "{message}"
  );
  // 16 MiB by default; 0 is no limit.
  let message = failed(run(
    r#"none | Process.Run("head" args: ["-c" "20000000" "/dev/zero"] bytes: true)"#,
  ));
  assert!(
    message.contains("exceeded max-output limit (16777216 bytes"),
    "{message}"
  );
  let value = completed(run(
    r#"none | Process.Run("head" args: ["-c" "20000000" "/dev/zero"] bytes: true max-output: 0)"#,
  ));
  assert_eq!(value.as_bytes().map(<[u8]>::len), Some(20_000_000));
}

/// One `Process.Run` wire on a bare mesh, run with `input`.
fn run_on_mesh(args: Vec<Arg>, input: Var, input_type: Type) -> Outcome {
  let mut mesh = Mesh::new();
  mesh.add_wire(WireDef {
    name: "main".into(),
    looped: false,
    flow: vec![ShardDef::with_args(&process::RUN, args)],
  });
  let wire = mesh.compile("main", input_type).unwrap();
  let id = mesh.spawn(&wire, input).unwrap();
  let deadline = Instant::now() + Duration::from_secs(60);
  while mesh.outcome(id).is_none() {
    assert!(Instant::now() < deadline, "did not finish");
    mesh.tick();
    mesh.wait(Some(Instant::now() + Duration::from_millis(5)), None);
  }
  mesh.outcome(id).unwrap().clone()
}

fn string(s: &str) -> ParamValue {
  ParamValue::Value(Var::string(s))
}

#[test]
fn large_stdin_and_stdout_do_not_deadlock() {
  // Far beyond any pipe buffer, both ways at once.
  let big: Vec<u8> = (0..8 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
  let outcome = run_on_mesh(
    vec![
      Arg::pos(string("cat")),
      Arg::named("bytes", ParamValue::Value(Var::Bool(true))),
    ],
    Var::bytes(&big),
    Type::bytes(),
  );
  let value = completed(outcome);
  assert_eq!(value.as_bytes().map(<[u8]>::len), Some(big.len()));
  assert!(value.as_bytes() == Some(&big[..]));
  // A large stderr alongside a large stdout.
  let value = completed(run(
    r#"none | Process.Shell("head -c 3000000 /dev/zero; head -c 3000000 /dev/zero >&2" full: true bytes: true)"#,
  ));
  assert_eq!(field(&value, "stdout").as_bytes().unwrap().len(), 3_000_000);
  assert_eq!(field(&value, "stderr").as_bytes().unwrap().len(), 3_000_000);
}

#[test]
fn a_child_that_stops_reading_stdin_is_not_an_error() {
  let big = vec![b'z'; 4 * 1024 * 1024];
  let value = completed(run_on_mesh(
    vec![
      Arg::pos(string("head")),
      Arg::named(
        "args",
        ParamValue::Value(Var::seq(vec![Var::string("-c"), Var::string("3")])),
      ),
    ],
    Var::bytes(&big),
    Type::bytes(),
  ));
  assert_eq!(text(&value), "zzz");
  // Never reads at all.
  let value = completed(run_on_mesh(
    vec![Arg::pos(string("true"))],
    Var::bytes(&big),
    Type::bytes(),
  ));
  assert_eq!(text(&value), "");
}

#[test]
fn nan_and_non_positive_timeouts_are_compose_errors() {
  for secs in [
    Var::Float(f64::NAN),
    Var::Float(f64::INFINITY),
    Var::Int(0),
    Var::Float(-0.5),
    // Too large for a duration or a deadline, or rounding to zero.
    Var::Float(1e300),
    Var::Int(i64::MAX),
    Var::Float(1e-12),
  ] {
    let mut mesh = Mesh::new();
    mesh.add_wire(WireDef {
      name: "main".into(),
      looped: false,
      flow: vec![ShardDef::with_args(
        &process::RUN,
        vec![
          Arg::pos(string("true")),
          Arg::named("timeout", ParamValue::Value(secs.clone())),
        ],
      )],
    });
    let err = mesh.compile("main", Type::none()).err().unwrap();
    let d = err.diagnostic().unwrap();
    assert_eq!(
      (d.phase.name(), d.code, d.param.as_deref()),
      ("compose", "invalid-argument-value", Some("timeout")),
      "{secs:?}"
    );
  }
}

// --- Process.Shell ---

#[test]
fn shell_runs_pipelines_and_expansions() {
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Shell("echo hello | tr a-z A-Z")"#
    ))),
    "HELLO\n"
  );
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Shell("X=21; echo $((X * 2))")"#
    ))),
    "42\n"
  );
  assert_eq!(
    text(&completed(run(
      r#""piped" | Process.Shell("cat | tr a-z A-Z")"#
    ))),
    "PIPED"
  );
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Shell("echo $0" shell: "/bin/sh")"#
    ))),
    "/bin/sh\n"
  );
  // The command from a variable.
  assert_eq!(
    text(&completed(run(
      r#""printf %s var" = cmd
      none | Process.Shell(cmd)"#
    ))),
    "var"
  );
  let message = failed(run(r#"none | Process.Shell("echo nope >&2; exit 2")"#));
  assert!(
    message.starts_with("Process.Shell: /bin/sh: exited with status 2: nope"),
    "{message}"
  );
  let message = failed(run(
    r#"none | Process.Shell("true" shell: "/otter/no-such-shell")"#,
  ));
  assert!(message.contains("failed to start"), "{message}");
}

#[test]
fn shell_flags_follow_the_shell_name() {
  assert_eq!(process::shell_flags("/bin/sh"), ["-c"]);
  assert_eq!(process::shell_flags("bash"), ["-c"]);
  assert_eq!(process::shell_flags("/usr/bin/fish"), ["-c"]);
  assert_eq!(process::shell_flags("cmd"), ["/C"]);
  assert_eq!(process::shell_flags(r"C:\Windows\System32\CMD.EXE"), ["/C"]);
  assert_eq!(
    process::shell_flags("powershell.exe"),
    ["-NoProfile", "-Command"]
  );
  assert_eq!(
    process::shell_flags("/usr/bin/pwsh"),
    ["-NoProfile", "-Command"]
  );
}

// --- Process.Env ---

#[test]
fn env_reads_variables() {
  let path = std::env::var("PATH").unwrap();
  assert_eq!(text(&completed(run(r#"none | Process.Env("PATH")"#))), path);
  assert_eq!(
    completed(run(
      r#"none | Process.Env("OTTER_SHELL_SURELY_MISSING_42")"#
    )),
    Var::None
  );
  assert_eq!(
    text(&completed(run(
      r#"none | Process.Env("OTTER_SHELL_SURELY_MISSING_42" default: "fallback")"#
    ))),
    "fallback"
  );
  // The default does not replace a set variable; names from variables.
  assert_eq!(
    text(&completed(run(
      r#""PATH" = name
      "x" = d
      none | Process.Env(name default: d)"#
    ))),
    path
  );
  // A name from a variable is checked at activation.
  let message = failed(run(
    r#""A=B" = name
    none | Process.Env(name)"#,
  ));
  assert!(
    message.contains("invalid environment variable name"),
    "{message}"
  );
  // The output type: String | None, or String with a default.
  has_problem(
    r#"none | Process.Env("HOME") | Process.Run("echo")"#,
    "input-type-mismatch",
    "",
  );
}

// --- Process.Cwd ---

#[test]
fn cwd_follows_fs_access() {
  let here = std::env::current_dir().unwrap();
  assert_eq!(
    text(&completed(run(r#"none | Process.Cwd"#))),
    here.to_str().unwrap()
  );
  let dir = TempDir::new("process-cwd");
  let value = completed(run_with(
    r#"none | Process.Cwd"#,
    access(FsAccess::within(dir.path()).unwrap()),
    None,
  ));
  assert_eq!(text(&value), dir.str());
  let message = failed(run_with(
    r#"none | Process.Cwd"#,
    access(FsAccess::denied()),
    None,
  ));
  assert!(message.contains("file access is denied"), "{message}");
}

// --- Process.Which ---

#[test]
fn which_finds_executables() {
  let sh = completed(run(r#"none | Process.Which("sh")"#));
  let sh = text(&sh);
  assert!(sh.ends_with("/sh"), "{sh}");
  assert!(Path::new(sh).is_file());
  assert_eq!(
    completed(run(r#"none | Process.Which("otter-no-such-program-xyz")"#)),
    Var::None
  );
  assert_eq!(completed(run(r#"none | Process.Which("")"#)), Var::None);
  assert_eq!(
    text(&completed(run(r#"none | Process.Which("/bin/sh")"#))),
    "/bin/sh"
  );
  assert_eq!(
    completed(run(r#"none | Process.Which("/otter/no/such")"#)),
    Var::None
  );

  // A relative path against a confined root; a file without the execute
  // bit is not an executable.
  use std::os::unix::fs::PermissionsExt;
  let dir = TempDir::new("which");
  let tool = dir.path().join("tool.sh");
  std::fs::write(&tool, "#!/bin/sh\necho tool\n").unwrap();
  std::fs::write(dir.path().join("plain.txt"), "x").unwrap();
  std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
  let within = || access(FsAccess::within(dir.path()).unwrap());
  let value = completed(run_with(
    r#"none | Process.Which("./tool.sh")"#,
    within(),
    None,
  ));
  assert_eq!(text(&value), dir.path().join("tool.sh").to_str().unwrap());
  let value = completed(run_with(
    r#"none | Process.Which("./plain.txt")"#,
    within(),
    None,
  ));
  assert_eq!(value, Var::None);
  // And the found path runs.
  let value = completed(run_with(
    r#"none | Process.Run("./tool.sh")"#,
    within(),
    None,
  ));
  assert_eq!(text(&value), "tool\n");

  // A path cannot leave the confined root, relative or absolute.
  for name in ["../../bin/sh", "/bin/sh", "sub/../../tool.sh"] {
    let message = failed(run_with(
      &format!(r#"none | Process.Which("{name}")"#),
      within(),
      None,
    ));
    assert!(
      message.starts_with("Process.Which: ") && message.contains("outside the allowed directory"),
      "{name}: {message}"
    );
  }
  // Denied: fails for bare names and paths alike, as Process.Run would.
  for name in ["sh", "/bin/sh", "./tool.sh"] {
    let message = failed(run_with(
      &format!(r#"none | Process.Which("{name}")"#),
      access(FsAccess::denied()),
      None,
    ));
    assert!(
      message.contains("file access is denied"),
      "{name}: {message}"
    );
  }
}

/// Set in the child process `which_searches_empty_and_relative_path_entries`
/// starts with a `PATH` of its own (`PATH` is process-wide, so the parent
/// never changes its own).
const WHICH_CHILD: &str = "OTTER_SHELL_WHICH_CHILD";

/// Empty and relative `PATH` entries resolve against the directory a child
/// would run in (the confined root), and are skipped when they lead out of
/// it. Runs its checks in a copy of this test binary started with that
/// `PATH`.
#[test]
fn which_searches_empty_and_relative_path_entries() {
  use std::os::unix::fs::PermissionsExt;
  let Some(root) = std::env::var_os(WHICH_CHILD) else {
    let base = TempDir::new("which-path");
    let root = base.path().join("root");
    for dir in ["root/bin", "outside/bin"] {
      std::fs::create_dir_all(base.path().join(dir)).unwrap();
    }
    for tool in [
      "root/here-tool",
      "root/bin/bin-tool",
      "outside/bin/out-tool",
    ] {
      let path = base.path().join(tool);
      std::fs::write(&path, "#!/bin/sh\n").unwrap();
      std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
      .args([
        "--exact",
        "which_searches_empty_and_relative_path_entries",
        "--test-threads=1",
      ])
      .env(WHICH_CHILD, &root)
      // An empty entry (`.`), a relative one, one leading out of the root,
      // and the system's.
      .env("PATH", "::bin:../outside/bin:/usr/bin:/bin")
      .output()
      .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
      output.status.success() && stdout.contains("1 passed"),
      "the child checks failed: {}\n{stdout}\n{}",
      output.status,
      String::from_utf8_lossy(&output.stderr)
    );
    return;
  };
  let root = PathBuf::from(root);
  let within = || access(FsAccess::within(&root).unwrap());
  let which = |name: &str| {
    completed(run_with(
      &format!(r#"none | Process.Which("{name}")"#),
      within(),
      None,
    ))
  };
  assert_eq!(
    text(&which("here-tool")),
    root.join("here-tool").to_str().unwrap()
  );
  assert_eq!(
    text(&which("bin-tool")),
    root.join("bin").join("bin-tool").to_str().unwrap()
  );
  // `../outside/bin` leaves the root: skipped.
  assert_eq!(which("out-tool"), Var::None);
  // Absolute entries are the host's, searched as they are.
  assert!(text(&which("sh")).ends_with("/sh"));
}

// --- compose diagnostics ---

#[test]
fn compose_checks_inputs_and_constant_arguments() {
  has_problem(r#"1 | Process.Run("echo")"#, "input-type-mismatch", "");
  has_problem(r#"[1] | Process.Shell("cat")"#, "input-type-mismatch", "");
  has_problem(
    r#"none | Process.Run("env" env: {"A=B": "x"})"#,
    "invalid-argument-value",
    "invalid environment variable name",
  );
  has_problem(
    r#"none | Process.Run("env" env: {A: 1})"#,
    "invalid-argument-value",
    "env value A must be a String",
  );
  has_problem(
    r#"none | Process.Run("echo" args: ["a" 1])"#,
    "invalid-argument-value",
    "argument 1 must be a String",
  );
  has_problem(
    r#"[1 2] = nums
    none | Process.Run("echo" args: nums)"#,
    "wrong-variable-type",
    "args must be a sequence of Strings",
  );
  has_problem(
    r#"{A: 1} = vars
    none | Process.Run("env" env: vars)"#,
    "wrong-variable-type",
    "env must be a table of Strings",
  );
  has_problem(
    r#"none | Process.Run("true" timeout: 0)"#,
    "invalid-argument-value",
    "timeout must be positive",
  );
  has_problem(
    r#"none | Process.Shell("true" timeout: -2.5)"#,
    "invalid-argument-value",
    "timeout must be positive",
  );
  has_problem(
    r#"none | Process.Run("true" timeout: 1e300)"#,
    "invalid-argument-value",
    "timeout is too large",
  );
  has_problem(
    r#"none | Process.Shell("true" timeout: 1e-12)"#,
    "invalid-argument-value",
    "timeout is too small",
  );
  has_problem(
    r#"none | Process.Run("true" max-output: -1)"#,
    "invalid-argument-value",
    "max-output must not be negative",
  );
  has_problem(
    r#"none | Process.Shell("true" max-output: -5)"#,
    "invalid-argument-value",
    "max-output must not be negative",
  );
  has_problem(
    r#"none | Process.Run("")"#,
    "invalid-argument-value",
    "executable must not be empty",
  );
  has_problem(
    r#"none | Process.Env("")"#,
    "invalid-argument-value",
    "must not be empty",
  );
  has_problem(
    r#"none | Process.Env("A=B")"#,
    "invalid-argument-value",
    "invalid environment variable name",
  );
  // Well-formed programs have no problems.
  assert_eq!(
    problems(r#"none | Process.Run("echo" args: ["a"] env: {A: "b"} timeout: 1.5 full: true)"#),
    []
  );
}

#[test]
fn the_catalog_describes_every_shard() {
  let catalog = catalog();
  for name in [
    "Process.Run",
    "Process.Shell",
    "Process.Env",
    "Process.Cwd",
    "Process.Which",
  ] {
    assert!(catalog.get(name).is_some(), "{name}");
  }
}
