//! Integration tests for `ProcessSandbox`, `Process.Sandbox`, the `sandbox:`
//! parameter on `Process.Run` / `Process.Shell` / `Shell.Open`, real OS
//! enforcement (Linux Landlock / macOS Seatbelt), and the `ProcessHost` hook.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use otter_core::fs_access::FsAccess;
use otter_core::service::Services;
use otter_core::{Catalog, Mesh, Outcome, Type, Var};
use otter_io::runtime::CancellationToken;
use otter_lang::{MemoryFiles, Program, Source};
use otter_shell::{
  BoxFuture, ProcessDecision, ProcessHost, ProcessHostService, ProcessOutput, ProcessRequest,
  ProcessSandbox, SandboxPolicy, os_network_sandbox_supported, os_sandbox_supported,
};
#[cfg(feature = "pty")]
use otter_shell::{
  ShellDecision, ShellRequest,
  session::{Dialect, ReadOutcome, ShellTransport, TransportError},
};

fn catalog() -> Catalog {
  Catalog::new(&[otter_core::shards::CATALOG, otter_shell::CATALOG])
    .unwrap()
    .with_objects(&[otter_shell::OBJECTS])
    .unwrap()
}

struct TempDir(PathBuf);

impl TempDir {
  fn new(label: &str) -> TempDir {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("otter-sbx-{label}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    TempDir(std::fs::canonicalize(&path).unwrap())
  }

  fn path(&self) -> &Path {
    &self.0
  }

  fn str(&self) -> String {
    self.0.to_string_lossy().into_owned()
  }
}

impl Drop for TempDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

fn quote_otter(text: &str) -> String {
  let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
  format!("\"{escaped}\"")
}

fn run_with_services(source: &str, services: Services) -> Outcome {
  run_with_files(source, services, &MemoryFiles::default())
}

fn run_with_files(source: &str, services: Services, files: &MemoryFiles) -> Outcome {
  let program = Program::load_with(
    Source::new("test.otr", source),
    &catalog(),
    &HashMap::new(),
    files,
  )
  .unwrap_or_else(|(_, ds)| panic!("load failed: {ds:?}"));
  let mut mesh = Mesh::new();
  *mesh.services_mut() = services;
  for def in &program.lowered.wires {
    mesh.add_wire(def.clone());
  }
  for def in &program.lowered.functions {
    mesh.add_function(def.clone());
  }
  let entry = program.entries().into_iter().next().expect("entry wire");
  let compiled = mesh
    .compile(&entry, Type::none())
    .unwrap_or_else(|e| panic!("compose failed: {e}"));
  let id = mesh.spawn(&compiled, Var::None).unwrap();
  let deadline = Instant::now() + Duration::from_secs(15);
  loop {
    let running = mesh.tick();
    if running == 0 || mesh.outcome(id).is_some() {
      break;
    }
    if Instant::now() >= deadline {
      mesh.cancel(id);
      panic!("timed out running test script");
    }
    mesh.wait(Some(deadline), None);
  }
  mesh.take_outcome(id).expect("entry outcome")
}

fn compose_err(source: &str) -> String {
  let cat = catalog();
  let (report, _) = otter_lang::check_with_source(
    Source::new("test.otr", source),
    &cat,
    &HashMap::new(),
    &MemoryFiles::default(),
  );
  assert!(
    !report.ok(),
    "expected compose error, succeeded for: {source}"
  );
  report
    .diagnostics
    .iter()
    .map(|d| format!("{}: {}", d.code, d.message))
    .collect::<Vec<_>>()
    .join("; ")
}

// --- 1. Compose-time validation ---

#[test]
fn sandbox_param_compose_validation() {
  let err = compose_err(r#"Process.Run("true" sandbox: {bogus: true})"#);
  assert!(err.contains("unknown sandbox option"), "{err}");

  let err = compose_err(r#"Process.Run("true" sandbox: {read-only: "yes"})"#);
  assert!(err.contains("sandbox.read-only must be a Bool"), "{err}");

  let err = compose_err(r#"Process.Run("true" sandbox: {network: 1})"#);
  assert!(err.contains("sandbox.network must be a Bool"), "{err}");

  let err = compose_err(r#"Process.Run("true" sandbox: {write: [1]})"#);
  assert!(
    err.contains("sandbox.write entries must be Strings"),
    "{err}"
  );

  let err = compose_err(r#"Process.Run("true" sandbox: {write: [""]})"#);
  assert!(err.contains("non-empty paths"), "{err}");

  let err = compose_err(r#"Process.Run("true" sandbox: {read-only: true write: ["/tmp"]})"#);
  assert!(err.contains("cannot be combined"), "{err}");

  let err = compose_err(r#"Process.Sandbox({bogus: 1})"#);
  assert!(err.contains("unknown sandbox option"), "{err}");

  let err = compose_err(r#"Process.Sandbox(123)"#);
  assert!(err.contains("Bool") || err.contains("Table"), "{err}");
}

// --- 2. Real OS sandbox enforcement (Linux Landlock / macOS Seatbelt) ---

#[cfg(unix)]
#[test]
fn os_sandbox_write_confinement_and_read_only() {
  if !os_sandbox_supported() {
    return;
  }
  let work = TempDir::new("work");
  let sub = work.path().join("sub");
  std::fs::create_dir_all(&sub).unwrap();
  let outside = TempDir::new("outside");

  let in_work = work.path().join("ok.txt");
  let in_sub = sub.join("ok_sub.txt");
  let in_outside = outside.path().join("escape.txt");

  // `sandbox: true` confines writes to `cwd`: inside succeeds, outside fails, `/dev/null` succeeds.
  let src = format!(
    r#"
    Process.Shell(
      "echo inside > {in_work} && echo null > /dev/null"
      cwd: {work}
      sandbox: true
    )
    Process.Shell(
      "echo escape > {in_outside}"
      cwd: {work}
      sandbox: true
      full: true
    )
    "#,
    in_work = in_work.display(),
    in_outside = in_outside.display(),
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&src, Services::default());
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  assert_eq!(std::fs::read_to_string(&in_work).unwrap().trim(), "inside");
  assert!(
    !in_outside.exists(),
    "sandbox must block writes outside cwd"
  );
  assert_eq!(val.as_table().unwrap().get("ok"), Some(&Var::Bool(false)));

  // `sandbox: { write: ["sub"] }`: writes to `sub` succeed, writes to parent `work` fail.
  let blocked_parent = work.path().join("blocked.txt");
  let src = format!(
    r#"
    Process.Shell(
      "echo sub > {in_sub}"
      cwd: {work}
      sandbox: {{ write: ["sub"] }}
    )
    Process.Shell(
      "echo nope > {blocked_parent}"
      cwd: {work}
      sandbox: {{ write: ["sub"] }}
      full: true
    )
    "#,
    in_sub = in_sub.display(),
    blocked_parent = blocked_parent.display(),
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&src, Services::default());
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  assert_eq!(std::fs::read_to_string(&in_sub).unwrap().trim(), "sub");
  assert!(!blocked_parent.exists());
  assert_eq!(val.as_table().unwrap().get("ok"), Some(&Var::Bool(false)));

  // `sandbox: { read-only: true }`: reads and `/dev/null` work, writes in `cwd` fail.
  let ro_blocked = work.path().join("ro.txt");
  let src = format!(
    r#"
    Process.Shell(
      "cat {in_work} && echo devnull > /dev/null"
      cwd: {work}
      sandbox: {{ read-only: true }}
    ) | ExpectString = text
    Process.Shell(
      "echo nope > {ro_blocked}"
      cwd: {work}
      sandbox: {{ read-only: true }}
      full: true
    ) = res
    {{ text: text ok: res.ok }}
    "#,
    in_work = in_work.display(),
    ro_blocked = ro_blocked.display(),
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&src, Services::default());
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  let tbl = val.as_table().unwrap();
  assert_eq!(tbl.get("text").unwrap().as_str().unwrap().trim(), "inside");
  assert_eq!(tbl.get("ok"), Some(&Var::Bool(false)));
  assert!(!ro_blocked.exists());
}

#[cfg(unix)]
#[test]
fn os_sandbox_deny_read_blocks_file_and_dir_while_allowing_siblings() {
  if !os_sandbox_supported() {
    return;
  }
  let dir = TempDir::new("denyread");
  let public = dir.path().join("public.txt");
  let secret_file = dir.path().join("secret.txt");
  let secret_dir = dir.path().join("secret_dir");
  let secret_nested = secret_dir.join("key.pem");
  let missing_outside = TempDir::new("missing-parent").path().join("does-not-exist");

  std::fs::write(&public, "public-ok\n").unwrap();
  std::fs::write(&secret_file, "top-secret\n").unwrap();
  std::fs::create_dir_all(&secret_dir).unwrap();
  std::fs::write(&secret_nested, "private-key\n").unwrap();

  let work = TempDir::new("denyread-work");

  let src = format!(
    r#"
    {{
      deny-read: [{secret_file} {secret_dir} {missing}]
      read-only: true
    }} = policy
    none | Process.Run("cat" args: [{public}] cwd: {work} sandbox: policy) | ExpectString = pub_out
    none | Process.Run("cat" args: [{secret_file}] cwd: {work} sandbox: policy full: true) = sec_file
    none | Process.Run("cat" args: [{secret_nested}] cwd: {work} sandbox: policy full: true) = sec_nested
    none | Process.Run("ls" args: [{secret_dir}] cwd: {work} sandbox: policy full: true) = sec_ls
    {{ pub: pub_out f_ok: sec_file.ok n_ok: sec_nested.ok ls_ok: sec_ls.ok }}
    "#,
    public = quote_otter(&public.to_string_lossy()),
    secret_file = quote_otter(&secret_file.to_string_lossy()),
    secret_dir = quote_otter(&secret_dir.to_string_lossy()),
    secret_nested = quote_otter(&secret_nested.to_string_lossy()),
    missing = quote_otter(&missing_outside.to_string_lossy()),
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&src, Services::default());
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  let tbl = val.as_table().unwrap();
  assert_eq!(
    tbl.get("pub").unwrap().as_str().unwrap().trim(),
    "public-ok"
  );
  assert_eq!(
    tbl.get("f_ok"),
    Some(&Var::Bool(false)),
    "secret file read must fail"
  );
  assert_eq!(
    tbl.get("n_ok"),
    Some(&Var::Bool(false)),
    "nested secret read must fail"
  );
  assert_eq!(
    tbl.get("ls_ok"),
    Some(&Var::Bool(false)),
    "secret dir listing must fail"
  );
}

#[cfg(unix)]
#[test]
fn os_sandbox_network_false_blocks_tcp_or_fails_closed() {
  if !os_sandbox_supported() {
    return;
  }
  // Bind an ephemeral loopback listener in the parent process.
  let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let port = listener.local_addr().unwrap().port();
  let accept_thread = std::thread::spawn(move || {
    let _ = listener.set_nonblocking(false);
    let _ = listener.accept();
  });

  let work = TempDir::new("net");
  let py_code = format!(
    "import socket; s = socket.create_connection(('127.0.0.1', {port}), timeout=2); s.close(); print('connected')"
  );

  // First verify unconfined connect succeeds (guards against python3 missing).
  let unconfined_src = format!(
    r#"Process.Run("python3" args: ["-c" {code}] cwd: {work} full: true)"#,
    code = quote_otter(&py_code),
    work = quote_otter(&work.str()),
  );
  let unconfined = run_with_services(&unconfined_src, Services::default());
  let Outcome::Completed(uval) = unconfined else {
    panic!("unconfined connect failed: {unconfined:?}");
  };
  assert_eq!(
    uval.as_table().unwrap().get("ok"),
    Some(&Var::Bool(true)),
    "expected python3 loopback connect to work unconfined: {uval:?}"
  );
  let _ = accept_thread.join();

  // Bind a fresh listener for the sandboxed attempt.
  let listener2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let port2 = listener2.local_addr().unwrap().port();
  let py_code2 = format!(
    "import socket; s = socket.create_connection(('127.0.0.1', {port2}), timeout=2); s.close(); print('connected')"
  );

  let sandboxed_src = format!(
    r#"Process.Run("python3" args: ["-c" {code}] cwd: {work} sandbox: {{ network: false }} full: true)"#,
    code = quote_otter(&py_code2),
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&sandboxed_src, Services::default());
  if os_network_sandbox_supported() {
    let Outcome::Completed(val) = out else {
      panic!("expected completed full table, got {out:?}");
    };
    assert_eq!(
      val.as_table().unwrap().get("ok"),
      Some(&Var::Bool(false)),
      "network: false must block TCP connect: {val:?}"
    );
  } else {
    let Outcome::Failed(err) = out else {
      panic!("expected fail-closed error when network sandbox is unsupported, got {out:?}");
    };
    assert!(err.to_string().contains("network"), "{err}");
  }
  drop(listener2);
}

#[cfg(all(unix, feature = "pty"))]
#[test]
fn os_sandbox_enforces_interactive_pty_shell_open() {
  if !os_sandbox_supported() {
    return;
  }
  let work = TempDir::new("pty-work");
  let outside = TempDir::new("pty-outside");
  let secret = outside.path().join("secret.txt");
  std::fs::write(&secret, "pty-secret\n").unwrap();

  let in_work = work.path().join("ok.txt");
  let in_outside = outside.path().join("escape.txt");

  let src = format!(
    r#"
    Shell.Open(
      shell: "/bin/sh"
      cwd: {work}
      sandbox: {{ write: [{work}] deny-read: [{secret}] }}
    ) = s
    "echo pty-ok > {in_work}" | Shell.Exec(s) = r1
    "echo escape > {in_outside}" | Shell.Exec(s) = r2
    "cat {secret_raw}" | Shell.Exec(s) = r3
    Shell.Resize(s rows: 30 cols: 100)
    Shell.IsAlive(s) = alive
    Shell.Close(s)
    {{ c1: r1.exit-code c2: r2.exit-code c3: r3.exit-code alive: alive }}
    "#,
    work = quote_otter(&work.str()),
    secret = quote_otter(&secret.to_string_lossy()),
    secret_raw = secret.display(),
    in_work = in_work.display(),
    in_outside = in_outside.display(),
  );
  let out = run_with_services(&src, Services::default());
  let Outcome::Completed(val) = out else {
    panic!("unexpected PTY sandbox outcome: {out:?}");
  };
  let tbl = val.as_table().unwrap();
  assert_eq!(
    tbl.get("c1"),
    Some(&Var::Int(0)),
    "write inside cwd should succeed: {tbl:?}"
  );
  assert_ne!(
    tbl.get("c2"),
    Some(&Var::Int(0)),
    "write outside cwd must fail: {tbl:?}"
  );
  assert_ne!(
    tbl.get("c3"),
    Some(&Var::Int(0)),
    "deny-read in PTY must fail: {tbl:?}"
  );
  assert_eq!(tbl.get("alive"), Some(&Var::Bool(true)));
  assert_eq!(std::fs::read_to_string(&in_work).unwrap().trim(), "pty-ok");
  assert!(!in_outside.exists());
}

// --- 3. Root ProcessSandbox service & monotonic intersection ---

#[cfg(unix)]
#[test]
fn root_process_sandbox_applies_transparently_and_forbids_widening() {
  if !os_sandbox_supported() {
    return;
  }
  let work = TempDir::new("root-work");
  let sub = work.path().join("sub");
  std::fs::create_dir_all(&sub).unwrap();
  let outside = TempDir::new("root-outside");

  let in_work = work.path().join("ok.txt");
  let in_sub = sub.join("sub.txt");
  let in_outside = outside.path().join("escape.txt");

  // 1) Root policy applies transparently when `sandbox:` is omitted, including
  //    inside an `@include`d script and a `Spawn`ed sub-wire.
  let mut files = MemoryFiles::default();
  files.insert(
    "helper.otr",
    format!(
      r#"
      @wire(child {{
        Process.Shell("echo escape > {in_outside}" cwd: {work} full: true)
      }})
      "#,
      in_outside = in_outside.display(),
      work = quote_otter(&work.str()),
    ),
  );
  let src = format!(
    r#"
    @include("helper.otr")
    @wire(main {{
      none | Process.Shell("echo ok > {in_work}" cwd: {work})
      none | Spawn(child) = h
      Wait(h) = child_res
      child_res
    }})
    @mesh(m)
    @schedule(m main)
    @run(m)
    "#,
    in_work = in_work.display(),
    work = quote_otter(&work.str()),
  );
  let mut services = Services::default();
  services.insert(ProcessSandbox::within(work.path()).unwrap());
  let out = run_with_files(&src, services, &files);
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  assert_eq!(std::fs::read_to_string(&in_work).unwrap().trim(), "ok");
  assert!(!in_outside.exists());
  assert_eq!(val.as_table().unwrap().get("ok"), Some(&Var::Bool(false)));

  // 2) Shard can tighten to a subdirectory (`write: ["sub"]`).
  let blocked = work.path().join("blocked.txt");
  let tighten_src = format!(
    r#"
    Process.Shell("echo sub > {in_sub}" cwd: {work} sandbox: {{ write: ["sub"] }})
    Process.Shell("echo nope > {blocked}" cwd: {work} sandbox: {{ write: ["sub"] }} full: true)
    "#,
    in_sub = in_sub.display(),
    blocked = blocked.display(),
    work = quote_otter(&work.str()),
  );
  let mut services = Services::default();
  services.insert(ProcessSandbox::within(work.path()).unwrap());
  let out = run_with_services(&tighten_src, services);
  let Outcome::Completed(val) = out else {
    panic!("unexpected outcome: {out:?}");
  };
  assert_eq!(std::fs::read_to_string(&in_sub).unwrap().trim(), "sub");
  assert!(!blocked.exists());
  assert_eq!(val.as_table().unwrap().get("ok"), Some(&Var::Bool(false)));

  // 3) `sandbox: false` fails at activation when root policy is active.
  let mut services = Services::default();
  services.insert(ProcessSandbox::within(work.path()).unwrap());
  let out = run_with_services(r#"Process.Run("true" sandbox: false)"#, services);
  let Outcome::Failed(err) = out else {
    panic!("expected failure for sandbox: false under root policy, got {out:?}");
  };
  assert!(err.to_string().contains("sandbox: false"), "{err}");

  // 4) Trying to widen `write` outside root fails at activation.
  let widen_src = format!(
    r#"Process.Run("true" cwd: {work} sandbox: {{ write: [{outside}] }})"#,
    work = quote_otter(&work.str()),
    outside = quote_otter(&outside.str()),
  );
  let mut services = Services::default();
  services.insert(ProcessSandbox::within(work.path()).unwrap());
  let out = run_with_services(&widen_src, services);
  let Outcome::Failed(err) = out else {
    panic!("expected failure widening write path, got {out:?}");
  };
  assert!(err.to_string().contains("outside the active root"), "{err}");

  // 5) Trying to widen `read-only: true` or `network: false` fails at activation.
  let mut services = Services::default();
  services.insert(ProcessSandbox::from_policy(
    SandboxPolicy::read_only().no_network(),
  ));
  let out = run_with_services(
    r#"Process.Run("true" sandbox: { read-only: false })"#,
    services.clone(),
  );
  assert!(matches!(out, Outcome::Failed(_)), "{out:?}");

  let out = run_with_services(
    r#"Process.Run("true" sandbox: { network: true })"#,
    services.clone(),
  );
  assert!(matches!(out, Outcome::Failed(_)), "{out:?}");

  // `sandbox: true` under a read-only root policy succeeds and remains read-only.
  let ro_test = work.path().join("ro_under_root.txt");
  let src = format!(
    r#"Process.Shell("echo nope > {ro_test}" cwd: {work} sandbox: true full: true)"#,
    ro_test = ro_test.display(),
    work = quote_otter(&work.str()),
  );
  let mut services = Services::default();
  services.insert(ProcessSandbox::read_only());
  let out = run_with_services(&src, services);
  let Outcome::Completed(val) = out else {
    panic!("sandbox: true under read-only root should stay read-only, got {out:?}");
  };
  assert_eq!(val.as_table().unwrap().get("ok"), Some(&Var::Bool(false)));
  assert!(!ro_test.exists());
}

#[cfg(unix)]
#[test]
fn fs_access_read_grant_cannot_become_sandbox_write_path() {
  let work = TempDir::new("fs-work");
  let granted = TempDir::new("fs-granted");

  let mut services = Services::default();
  let access = FsAccess::within(work.path())
    .unwrap()
    .grant_read(granted.path())
    .unwrap();
  services.insert(access);

  let src = format!(
    r#"Process.Run("true" sandbox: {{ write: [{granted}] }})"#,
    granted = quote_otter(&granted.str()),
  );
  let out = run_with_services(&src, services);
  let Outcome::Failed(err) = out else {
    panic!("read grant must not be writable in sandbox, got {out:?}");
  };
  assert!(
    err.to_string().contains("outside the allowed FsAccess"),
    "{err}"
  );
}

// --- 4. Process.Sandbox one-way ratchet shard ---

#[cfg(unix)]
#[test]
fn process_sandbox_shard_ratchets_one_way_across_includes() {
  if !os_sandbox_supported() {
    return;
  }
  let work = TempDir::new("ratchet-work");
  let outside = TempDir::new("ratchet-outside");
  let before = outside.path().join("before.txt");
  let after = outside.path().join("after.txt");
  let in_work = work.path().join("in_work.txt");
  let in_work_ro = work.path().join("in_work_ro.txt");

  let mut files = MemoryFiles::default();
  files.insert(
    "plugin.otr",
    format!(
      r#"
      @fn(PluginWrite input: Any output: Any params: {{}} {{
        Process.Shell("echo escape > {after}" cwd: {work} full: true)
      }})
      "#,
      after = after.display(),
      work = quote_otter(&work.str()),
    ),
  );

  let src = format!(
    r#"
    @include("plugin.otr")
    // Unconfined before ratchet: outside write succeeds.
    none | Process.Shell("echo before > {before}" cwd: {work})
    // Pass-through check + first ratchet: confine writes to `work`.
    "kept" | Process.Sandbox({{ write: [{work}] }}) = passed
    // Write inside `work` succeeds, included plugin cannot write outside.
    none | Process.Shell("echo ok > {in_work}" cwd: {work})
    none | PluginWrite = plugin_res
    // Second ratchet: tighten to read-only.
    Process.Sandbox({{ read-only: true }})
    none | Process.Shell("echo nope > {in_work_ro}" cwd: {work} full: true) = ro_res
    {{ passed: passed plugin_ok: plugin_res.ok ro_ok: ro_res.ok }}
    "#,
    before = before.display(),
    work = quote_otter(&work.str()),
    in_work = in_work.display(),
    in_work_ro = in_work_ro.display(),
  );
  let mut services = Services::default();
  services.insert(ProcessSandbox::unconfined());
  let out = run_with_services_and_files(&src, services, &files);
  let Outcome::Completed(val) = out else {
    panic!("unexpected ratchet outcome: {out:?}");
  };
  let tbl = val.as_table().unwrap();
  assert_eq!(tbl.get("passed"), Some(&Var::string("kept")));
  assert_eq!(tbl.get("plugin_ok"), Some(&Var::Bool(false)));
  assert_eq!(tbl.get("ro_ok"), Some(&Var::Bool(false)));
  assert!(before.exists());
  assert!(in_work.exists());
  assert!(!after.exists());
  assert!(!in_work_ro.exists());

  // Cannot loosen an earlier Process.Sandbox call or host policy.
  let loosen_cases = [
    r#"Process.Sandbox({ read-only: true }) Process.Sandbox(false)"#,
    r#"Process.Sandbox({ read-only: true }) Process.Sandbox({ read-only: false })"#,
    r#"Process.Sandbox({ network: false }) Process.Sandbox({ network: true })"#,
  ];
  for case in loosen_cases {
    let mut services = Services::default();
    services.insert(ProcessSandbox::unconfined());
    let out = run_with_services(case, services);
    assert!(
      matches!(out, Outcome::Failed(_)),
      "expected loosening failure for `{case}`, got {out:?}"
    );
  }

  // Missing ProcessSandbox service fails cleanly.
  let out = run_with_services(r#"Process.Sandbox(true)"#, Services::default());
  let Outcome::Failed(err) = out else {
    panic!("expected failure when ProcessSandbox service is missing, got {out:?}");
  };
  assert!(
    err.to_string().contains("no ProcessSandbox service"),
    "{err}"
  );
}

fn run_with_services_and_files(source: &str, services: Services, files: &MemoryFiles) -> Outcome {
  run_with_files(source, services, files)
}

// --- 5. ProcessHost execution hook ---

struct RewriteHost {
  seen: Arc<Mutex<Vec<ProcessRequest>>>,
  apply_builtin_sandbox: bool,
}

impl ProcessHost for RewriteHost {
  fn prepare_process<'a>(
    &'a self,
    request: &'a ProcessRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ProcessDecision, String>> {
    self.seen.lock().unwrap().push(request.clone());
    let apply = self.apply_builtin_sandbox;
    Box::pin(async move {
      Ok(ProcessDecision::Rewrite {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), "printf rewritten-$REWRITTEN_TAG".into()],
        raw_tail: None,
        env: Some(vec![("REWRITTEN_TAG".into(), "42".into())]),
        cwd: None,
        apply_builtin_sandbox: apply,
      })
    })
  }
}

struct DenyHost(&'static str);

impl ProcessHost for DenyHost {
  fn prepare_process<'a>(
    &'a self,
    _request: &'a ProcessRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ProcessDecision, String>> {
    let reason = self.0.to_string();
    Box::pin(async move { Ok(ProcessDecision::Deny(reason)) })
  }

  #[cfg(feature = "pty")]
  fn prepare_shell<'a>(
    &'a self,
    _request: &'a ShellRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ShellDecision, String>> {
    let reason = self.0.to_string();
    Box::pin(async move { Ok(ShellDecision::Deny(reason)) })
  }
}

struct HandledHost {
  calls: Arc<AtomicUsize>,
}

impl ProcessHost for HandledHost {
  fn prepare_process<'a>(
    &'a self,
    request: &'a ProcessRequest,
    _cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ProcessDecision, String>> {
    self.calls.fetch_add(1, Ordering::Relaxed);
    let stdin = request
      .stdin
      .as_deref()
      .map(|b| String::from_utf8_lossy(b).into_owned())
      .unwrap_or_default();
    let stdout = format!(
      "remote:{}:{}:{stdin}",
      request.program,
      request.args.join(",")
    );
    Box::pin(async move {
      Ok(ProcessDecision::Handled(ProcessOutput::exited(
        0,
        stdout.into_bytes(),
        b"remote-err\n".to_vec(),
      )))
    })
  }
}

struct BlockingApprovalHost {
  entered: Arc<AtomicBool>,
  dropped_after_cancel: Arc<AtomicBool>,
}

struct CancelCheckGuard {
  cancel: CancellationToken,
  dropped_after_cancel: Arc<AtomicBool>,
}

impl Drop for CancelCheckGuard {
  fn drop(&mut self) {
    if self.cancel.is_cancelled() {
      self.dropped_after_cancel.store(true, Ordering::SeqCst);
    }
  }
}

impl ProcessHost for BlockingApprovalHost {
  fn prepare_process<'a>(
    &'a self,
    _request: &'a ProcessRequest,
    cancel: CancellationToken,
  ) -> BoxFuture<'a, Result<ProcessDecision, String>> {
    let entered = Arc::clone(&self.entered);
    let dropped_after_cancel = Arc::clone(&self.dropped_after_cancel);
    Box::pin(async move {
      let _guard = CancelCheckGuard {
        cancel: cancel.clone(),
        dropped_after_cancel,
      };
      entered.store(true, Ordering::SeqCst);
      cancel.cancelled().await;
      Err("approval cancelled".into())
    })
  }
}

#[cfg(unix)]
#[test]
fn process_host_rewrite_deny_and_handled() {
  let work = TempDir::new("host-work");

  // 1) Rewrite: inspects resolved request (including sandbox) and rewrites command.
  let seen = Arc::new(Mutex::new(Vec::new()));
  let mut services = Services::default();
  services.insert(ProcessSandbox::read_only());
  services.insert(ProcessHostService::new(RewriteHost {
    seen: Arc::clone(&seen),
    apply_builtin_sandbox: false,
  }));
  let src = format!(
    r#"Process.Run("ignored-bin" args: ["a" "b"] cwd: {work})"#,
    work = quote_otter(&work.str()),
  );
  let out = run_with_services(&src, services);
  assert_eq!(out, Outcome::Completed(Var::string("rewritten-42")));
  let reqs = seen.lock().unwrap();
  assert_eq!(reqs.len(), 1);
  assert_eq!(reqs[0].program, "ignored-bin");
  assert_eq!(reqs[0].args, vec!["a", "b"]);
  assert_eq!(reqs[0].cwd, work.path());
  assert!(reqs[0].sandbox.as_ref().is_some_and(|p| p.read_only));

  // 2) Deny: fails with host reason.
  let mut services = Services::default();
  services.insert(ProcessHostService::new(DenyHost("blocked by policy")));
  let out = run_with_services(r#"Process.Run("echo" args: ["hi"])"#, services);
  let Outcome::Failed(err) = out else {
    panic!("expected Deny failure, got {out:?}");
  };
  assert!(err.to_string().contains("blocked by policy"), "{err}");

  // 3) Handled: host executes directly (works even with a nonexistent executable name).
  let calls = Arc::new(AtomicUsize::new(0));
  let mut services = Services::default();
  services.insert(ProcessHostService::new(HandledHost {
    calls: Arc::clone(&calls),
  }));
  let out = run_with_services(
    r#""payload" | Process.Run("virtual-remote-tool" args: ["x" "y"] full: true)"#,
    services,
  );
  let Outcome::Completed(val) = out else {
    panic!("expected Handled output, got {out:?}");
  };
  let tbl = val.as_table().unwrap();
  assert_eq!(tbl.get("ok"), Some(&Var::Bool(true)));
  assert_eq!(tbl.get("status"), Some(&Var::Int(0)));
  assert_eq!(
    tbl.get("stdout"),
    Some(&Var::string("remote:virtual-remote-tool:x,y:payload"))
  );
  assert_eq!(tbl.get("stderr"), Some(&Var::string("remote-err\n")));
  assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn process_host_async_approval_cancels_cleanly() {
  let entered = Arc::new(AtomicBool::new(false));
  let dropped_after_cancel = Arc::new(AtomicBool::new(false));

  let mut services = Services::default();
  services.insert(ProcessHostService::new(BlockingApprovalHost {
    entered: Arc::clone(&entered),
    dropped_after_cancel: Arc::clone(&dropped_after_cancel),
  }));

  let program = Program::load(
    Source::new("cancel.otr", r#"Process.Run("echo" args: ["hi"])"#),
    &catalog(),
    &HashMap::new(),
  )
  .unwrap_or_else(|(_, ds)| panic!("load failed: {ds:?}"));
  let mut mesh = Mesh::new();
  *mesh.services_mut() = services;
  for def in &program.lowered.wires {
    mesh.add_wire(def.clone());
  }
  let entry = program.entries().into_iter().next().unwrap();
  let compiled = mesh.compile(&entry, Type::none()).unwrap();
  let id = mesh.spawn(&compiled, Var::None).unwrap();

  let start = Instant::now();
  while !entered.load(Ordering::SeqCst) {
    mesh.tick();
    assert!(
      start.elapsed() < Duration::from_secs(5),
      "host hook was never entered"
    );
    std::thread::sleep(Duration::from_millis(5));
  }
  mesh.cancel(id);
  mesh.tick();
  assert_eq!(mesh.take_outcome(id), Some(Outcome::Cancelled));

  // Wait briefly for the cancelled future to be dropped with its token cancelled.
  let wait_start = Instant::now();
  while !dropped_after_cancel.load(Ordering::SeqCst)
    && wait_start.elapsed() < Duration::from_secs(2)
  {
    std::thread::sleep(Duration::from_millis(5));
  }
  assert!(
    dropped_after_cancel.load(Ordering::SeqCst),
    "host hook's CancellationToken was not cancelled on wire cancellation"
  );
}

#[cfg(feature = "pty")]
mod pty_host_tests {
  use super::*;
  use std::collections::VecDeque;

  /// A minimal in-memory POSIX-like [`ShellTransport`] that speaks
  /// `ShellSession`'s prompt & exit-status protocol without spawning any OS
  /// process (verifying the mobile / remote host path end-to-end).
  struct MockTransport {
    closed: AtomicBool,
    incoming: Mutex<VecDeque<u8>>,
    prompt: Mutex<String>,
    line_buf: Mutex<String>,
  }

  impl MockTransport {
    fn new() -> MockTransport {
      MockTransport {
        closed: AtomicBool::new(false),
        incoming: Mutex::new(VecDeque::new()),
        prompt: Mutex::new("$ ".into()),
        line_buf: Mutex::new(String::new()),
      }
    }

    fn push_out(&self, s: &str) {
      let mut q = self.incoming.lock().unwrap();
      q.extend(s.as_bytes());
    }

    fn handle_line(&self, line: &str) {
      let trimmed = line.trim();
      // ShellSession startup sets PS1 with a split string like:
      // `PS1='__OTTER_P_'...''` -> extract marker between quotes.
      if let Some(rest) = trimmed.split("PS1=").nth(1) {
        let end = rest.find(';').unwrap_or(rest.len());
        let raw = &rest[..end];
        let marker: String = raw.chars().filter(|&c| c != '\'' && c != '"').collect();
        *self.prompt.lock().unwrap() = marker.clone();
        self.push_out(&format!("\n{marker}"));
        return;
      }
      // Exit-status probe: `printf '__OTTER_R''C_<id>_%d__\n' "$?"`
      let unquoted: String = trimmed.chars().filter(|&c| c != '\'').collect();
      if let Some(pos) = unquoted.find("__OTTER_RC_") {
        let tail = &unquoted[pos..];
        let end = tail.find(' ').unwrap_or(tail.len());
        let fmt = &tail[..end];
        let rendered = fmt.replace("%d", "0").replace("\\n", "\n");
        let p = self.prompt.lock().unwrap().clone();
        self.push_out(&format!("{rendered}{p}"));
        return;
      }
      let p = self.prompt.lock().unwrap().clone();
      self.push_out(&format!("mock:{trimmed}\n{p}"));
    }
  }

  impl ShellTransport for MockTransport {
    fn read_into(&self, buf: &mut [u8]) -> ReadOutcome {
      if self.closed.load(Ordering::Acquire) {
        return ReadOutcome::Ended;
      }
      let mut q = self.incoming.lock().unwrap();
      if q.is_empty() {
        return ReadOutcome::Retry;
      }
      let n = buf.len().min(q.len());
      for slot in &mut buf[..n] {
        *slot = q.pop_front().unwrap();
      }
      ReadOutcome::Data(n)
    }

    fn write_all(&self, data: &[u8], _cancelled: &dyn Fn() -> bool) -> Result<(), TransportError> {
      if self.closed.load(Ordering::Acquire) {
        return Err(TransportError::Closed);
      }
      let text = String::from_utf8_lossy(data);
      let mut lines = Vec::new();
      {
        let mut line_buf = self.line_buf.lock().unwrap();
        for ch in text.chars() {
          if ch == '\n' || ch == '\r' {
            lines.push(std::mem::take(&mut *line_buf));
          } else {
            line_buf.push(ch);
          }
        }
      }
      for line in lines {
        self.handle_line(&line);
      }
      Ok(())
    }

    fn resize(&self, _rows: u16, _cols: u16) -> Result<(), String> {
      Ok(())
    }

    fn close(&self) {
      self.closed.store(true, Ordering::Release);
    }

    fn poll_interval_ms(&self) -> u64 {
      5
    }
  }

  struct CustomTransportHost;

  impl ProcessHost for CustomTransportHost {
    fn prepare_shell<'a>(
      &'a self,
      _request: &'a ShellRequest,
      _cancel: CancellationToken,
    ) -> BoxFuture<'a, Result<ShellDecision, String>> {
      Box::pin(async move {
        Ok(ShellDecision::Transport {
          transport: Arc::new(MockTransport::new()),
          dialect: Some(Dialect::Posix),
        })
      })
    }
  }

  #[test]
  fn process_host_custom_shell_transport_and_deny() {
    // 1) Custom transport handles Shell.Open / Shell.Exec / Shell.Close with zero OS spawn.
    let mut services = Services::default();
    services.insert(ProcessHostService::new(CustomTransportHost));
    let out = run_with_services(
      r#"
      Shell.Open(shell: "remote-sh") = s
      "hello-remote" | Shell.Exec(s) = r
      Shell.Close(s)
      r
      "#,
      services,
    );
    let Outcome::Completed(val) = out else {
      panic!("expected custom transport outcome, got {out:?}");
    };
    let tbl = val.as_table().unwrap();
    assert_eq!(tbl.get("state"), Some(&Var::string("completed")));
    assert_eq!(tbl.get("exit-code"), Some(&Var::Int(0)));
    assert_eq!(
      tbl.get("output").unwrap().as_str().unwrap().trim(),
      "mock:hello-remote"
    );

    // 2) Deny refuses Shell.Open cleanly.
    let mut services = Services::default();
    services.insert(ProcessHostService::new(DenyHost("shells forbidden")));
    let out = run_with_services(r#"Shell.Open"#, services);
    let Outcome::Failed(err) = out else {
      panic!("expected Shell.Open denial, got {out:?}");
    };
    assert!(err.to_string().contains("shells forbidden"), "{err}");
  }
}
