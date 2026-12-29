//! The `otter` command end to end.

use std::process::Command;

fn script(name: &str, text: &str) -> String {
  let dir = std::env::temp_dir().join(format!("otter-cli-{}", std::process::id()));
  std::fs::create_dir_all(&dir).unwrap();
  let path = dir.join(name);
  std::fs::write(&path, text).unwrap();
  path.to_string_lossy().into_owned()
}

fn otter(args: &[&str]) -> (i32, String, String) {
  let out = Command::new(env!("CARGO_BIN_EXE_otter"))
    .args(args)
    .output()
    .unwrap();
  (
    out.status.code().unwrap_or(-1),
    String::from_utf8_lossy(&out.stdout).into_owned(),
    String::from_utf8_lossy(&out.stderr).into_owned(),
  )
}

#[test]
fn check_json_reports_located_diagnostics() {
  let file = script("bad.shs", "0 | Var(n)\n\"a\" | Add(2)\n");
  let (code, out, _) = otter(&["check", "--json", &file]);
  assert_eq!(code, 1);
  assert!(out.starts_with("{\"ok\":false,"), "{out}");
  assert!(out.contains("\"code\":\"input-type-mismatch\""), "{out}");
  assert!(out.contains("\"line\":2,\"column\":7"), "{out}");

  let (code, _, err) = otter(&["check", &file]);
  assert_eq!(code, 1);
  assert!(
    err.contains("bad.shs:2:7: compose error: Math.Add needs Int, Float, Float2, Float3 or Float4 input, got String"),
    "{err}"
  );
  assert!(err.contains("  2 | \"a\" | Add(2)\n    |       ^"), "{err}");
}

#[test]
fn check_ok_and_run_with_script_arguments() {
  let file = script("ok.shs", "@n = text\n40 | Add(2)\n");
  let (code, out, _) = otter(&["check", "--json", &file, "n:hello"]);
  assert_eq!(code, 0, "{out}");
  assert!(
    out.starts_with(&format!(
      "{{\"ok\":true,\"file\":\"{file}\",\"diagnostics\":[],\"wires\":["
    )),
    "{out}"
  );
  assert!(
    out.contains("\"input\":\"Int\",\"output\":\"Int\""),
    "{out}"
  );
  // Script arguments may come before the file.
  let (code, _, err) = otter(&["check", "n:hello", &file]);
  assert_eq!(code, 0, "{err}");
  let (code, out, err) = otter(&["run", &file, "n:hello"]);
  assert_eq!((code, out.as_str()), (0, "root: 42\n"), "{err}");
}

#[test]
fn run_json_separates_the_log_from_wire_results() {
  // A log line that looks like a result line stays in `log`.
  let file = script(
    "json.shs",
    "@wire(main { 1 | Log(\"main\") Maybe({[1] | Take(3)}) \"a\\\"b\" | Log })\n@mesh(m) @schedule(m,main) @run(m)\n",
  );
  let (code, out, err) = otter(&["run", "--json", &file]);
  assert_eq!((code, err.as_str()), (0, ""), "{out}");
  let expected = format!(
    r#"{{"ok":true,"file":"{file}","diagnostics":[],"log":["main: 1","Maybe: activation error: Take: index 3 is out of range (length 1)","a\"b"],"outcomes":[{{"wire":"main","outcome":"completed","value":"\"a\\\"b\""}}],"spawned_failures":[]}}"#
  );
  assert_eq!(out.trim(), expected);
  let failing = script("fail.shs", "[1] | Take(3)\n");
  let (code, out, _) = otter(&["run", "--json", &failing]);
  assert_eq!(code, 1);
  assert!(
    out.contains(r#""ok":false"#)
      && out.contains(r#""outcome":"failed","error":"activation error: Take"#),
    "{out}"
  );
  let unknown = script("unknown.shs", "Nope\n");
  let (code, out, _) = otter(&["run", "--json", &unknown]);
  assert_eq!(code, 1);
  assert!(
    out.contains(r#""code":"unknown-shard""#) && out.contains(r#""log":[],"outcomes":[]"#),
    "{out}"
  );
}

#[test]
fn syntax_errors_are_rendered_with_the_source_line() {
  let file = script("syntax.shs", "\"Hello\" | Log(\n");
  let (code, _, err) = otter(&["check", &file]);
  assert_eq!(code, 1);
  assert!(err.contains("syntax.shs:1:14: parse error: missing `)` for the parameters of `Log` opened at 1:14 [unclosed]"), "{err}");
}

#[test]
fn catalog_commands() {
  let (code, out, _) = otter(&["describe", "Add"]);
  assert_eq!(code, 0);
  assert!(
    out.contains("\"name\":\"Math.Add\",\"aliases\":[\"Add\"]"),
    "{out}"
  );
  let (code, _, err) = otter(&["describe", "Ad"]);
  assert_eq!(code, 2);
  assert!(err.contains("did you mean: Add"), "{err}");
  let (code, out, _) = otter(&["search", "http"]);
  assert_eq!(code, 0);
  assert!(out.contains("Http.Get: "), "{out}");
  let (code, _, err) = otter(&[]);
  assert_eq!(code, 2);
  assert!(err.contains("usage:"));
}

/// `otter watch <file>`, its stdout and stderr read as lines; killed on
/// drop.
struct Watch {
  child: std::process::Child,
  lines: std::sync::mpsc::Receiver<String>,
}

impl Watch {
  fn start(file: &str) -> Self {
    use std::io::BufRead;
    use std::process::Stdio;
    let mut child = Command::new(env!("CARGO_BIN_EXE_otter"))
      .arg("watch")
      .arg(file)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped())
      .spawn()
      .unwrap();
    let (send, lines) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let errors = send.clone();
    std::thread::spawn(move || {
      for line in std::io::BufReader::new(stdout).lines() {
        if send.send(line.unwrap()).is_err() {
          break;
        }
      }
    });
    std::thread::spawn(move || {
      for line in std::io::BufReader::new(stderr).lines() {
        if errors.send(line.unwrap()).is_err() {
          break;
        }
      }
    });
    Watch { child, lines }
  }

  /// The next line containing `expected`, waiting up to 10 s.
  fn wait_for(&self, expected: &str) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
      let line = self
        .lines
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .unwrap_or_else(|e| panic!("waiting for {expected}: {e}"));
      if line.contains(expected) {
        break line;
      }
    }
  }

  /// A command line on stdin (`r` restarts, `q` quits).
  fn send(&mut self, command: &str) {
    use std::io::Write;
    let stdin = self.child.stdin.as_mut().unwrap();
    writeln!(stdin, "{command}").unwrap();
  }

  fn exits_cleanly(mut self) -> bool {
    self.child.wait().unwrap().success()
  }
}

impl Drop for Watch {
  fn drop(&mut self) {
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

#[test]
fn watch_reloads_atomic_saves_and_keeps_running_after_rejected_edits() {
  let file = script("watch.shs", "41");
  let mut watch = Watch::start(&file);
  watch.wait_for("root: 41");
  std::fs::write(&file, "unknown").unwrap();
  watch.wait_for("edit rejected; previous execution retained");
  let replacement = format!("{file}.new");
  std::fs::write(&replacement, "42").unwrap();
  std::fs::rename(&replacement, &file).unwrap();
  watch.wait_for("root: 42");
  let live = |output, body| {
    format!(
      r#"@fn(Inner input: None output: {output} params: {{n: Int}} {{{body}}})
@wire(main {{Keep(n 0) Inc(n) Inner(n: n)}} looped: true)
@mesh(m) @schedule(m main) @run(m fps: 10)"#
    )
  };
  std::fs::write(&file, live("String", r#"f"old {n}" Log"#)).unwrap();
  watch.wait_for("old 1");
  std::fs::write(&file, live("String", r#"f"new {n}" Log"#)).unwrap();
  let line = watch.wait_for("new ");
  assert!(line.strip_prefix("new ").unwrap().parse::<i64>().unwrap() > 1);
  // A changed interface is rejected; explicit restart accepts it and
  // resets script locals without restarting the watching process.
  std::fs::write(&file, live("Int", r#"f"restart {n}" Log 123"#)).unwrap();
  watch.wait_for("edit rejected; previous execution retained");
  watch.send("r");
  watch.wait_for("restart 1");
  std::fs::write(&file, r#""pending" Log Pause(1000.0)"#).unwrap();
  watch.wait_for("pending");
  watch.send("q");
  watch.wait_for("root: cancelled");
  assert!(watch.exits_cleanly());
}

const GREET_TOOL: &str = r#"
@fn(Greet input: {input: {} env: {} working-dir: String} output: String params: {} {
  input.input.name | If({IsString} {ExpectString} {"" | Fail}) = name
  name | When({Is("boom")} {"no booms" | Fail})
  f"greeting {name}" | Log
  f"Hello, {name}!"
})
{
  definition: {
    name: "greet"
    description: "Greets someone."
    parameters: {type: "object" properties: {name: {type: "string"}} required: ["name"]}
  }
  use: "Greet"
}
"#;

#[test]
fn tool_prints_its_definition_and_runs_with_json_arguments() {
  let file = script("greet.shs", GREET_TOOL);
  let (code, out, err) = otter(&["tool", &file]);
  assert_eq!(code, 0, "{err}");
  assert_eq!(
    out.trim_end(),
    r#"{"name":"greet","description":"Greets someone.","parameters":{"properties":{"name":{"type":"string"}},"required":["name"],"type":"object"}}"#
  );

  // The output on stdout, the log on stderr.
  let (code, out, err) = otter(&["tool", &file, r#"{"name": "Ann"}"#]);
  assert_eq!(code, 0, "{err}");
  assert_eq!(out, "Hello, Ann!\n");
  assert!(err.contains("greeting Ann"), "{err}");

  let (code, out, err) = otter(&["tool", &file, r#"{"name": "boom"}"#]);
  assert_eq!(code, 1);
  assert_eq!(out, "");
  assert!(err.contains("greet: failed: no booms"), "{err}");

  let (code, _, err) = otter(&["tool", &file, "[1]"]);
  assert_eq!(code, 2);
  assert!(err.contains("must be a JSON object"), "{err}");
  let (code, _, err) = otter(&["tool", &file, "{"]);
  assert_eq!(code, 2);
  assert!(err.contains("invalid JSON"), "{err}");

  // A function that calls itself, on the call's own mesh.
  let sum = script(
    "sum.otr",
    r#"@fn(Sum input: Int output: Int params: {} { = n
  n | If({IsLessEqual(0)} {0} {n | Math.Subtract(1) | Sum | Math.Add(n)})
})
@fn(Go input: {input: {} env: {} working-dir: String} output: String params: {} {
  input.input = args
  args.n | ExpectInt(default: 1) | Sum | ToString
})
{definition: {name: "sum"} use: "Go"}
"#,
  );
  let (code, out, err) = otter(&["tool", &sum, r#"{"n": 4}"#]);
  assert_eq!((code, out.as_str()), (0, "10\n"), "{err}");

  // A script that is not a tool is reported at load, with its location.
  let bad = script("not-a-tool.shs", "\"a\" | Add(1)\n");
  let (code, _, err) = otter(&["tool", &bad]);
  assert_eq!(code, 1);
  assert!(err.contains("not-a-tool.shs:1:"), "{err}");
}

/// The Google Flights example tools (examples/tools/flights).
mod flights {
  use super::otter;

  fn tool(name: &str) -> String {
    format!(
      "{}/../../examples/tools/flights/{name}",
      env!("CARGO_MANIFEST_DIR")
    )
  }

  #[test]
  fn the_flights_tools_load_and_describe_themselves() {
    for (file, name, required) in [
      (
        "search-flights.otr",
        "google_flights_search",
        r#""required":["from","to","date"]"#,
      ),
      (
        "cheap-dates.otr",
        "google_flights_cheap_dates",
        r#""required":["from","to","from-date","to-date"]"#,
      ),
    ] {
      let (code, out, err) = otter(&["tool", &tool(file)]);
      assert_eq!(code, 0, "{file}: {err}");
      assert!(
        out.starts_with(&format!("{{\"name\":\"{name}\",\"description\":\"")),
        "{out}"
      );
      assert!(out.contains(required), "{out}");
    }
    // Missing arguments fail before any request.
    let (code, _, err) = otter(&["tool", &tool("search-flights.otr"), r#"{"from": "KIX"}"#]);
    assert_eq!(code, 1);
    assert!(err.contains("from, to and date are required"), "{err}");
    let (code, _, err) = otter(&["tool", &tool("cheap-dates.otr"), "{}"]);
    assert_eq!(code, 1);
    assert!(
      err.contains("from, to, from-date and to-date are required"),
      "{err}"
    );
    // A reversed range fails before any request, rather than scanning one day.
    let reversed =
      r#"{"from": "KIX", "to": "NRT", "from-date": "2026-12-10", "to-date": "2026-12-01"}"#;
    let (code, _, err) = otter(&["tool", &tool("cheap-dates.otr"), reversed]);
    assert_eq!(code, 1);
    assert!(err.contains("to-date is before from-date"), "{err}");
  }

  /// A date `days` from today, as `YYYY-MM-DD` (UTC).
  fn date_in(days: u64) -> String {
    let secs = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      .as_secs();
    // Howard Hinnant's civil_from_days.
    let z = (secs / 86_400 + days) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
  }

  /// Searches Google Flights for real: needs the network, and Google may
  /// rate-limit. `cargo test -p otter-cli --test cli -- --ignored flights`.
  #[test]
  #[ignore = "queries the live Google Flights website"]
  fn live_search() {
    let args = format!(
      r#"{{"from": "KIX", "to": "NRT", "date": "{}", "max-stops": 0}}"#,
      date_in(30)
    );
    let (code, out, err) = otter(&["tool", &tool("search-flights.otr"), &args]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("One-way KIX -> NRT on "), "{out}");
    assert!(out.contains(" - nonstop\n"), "{out}");
    assert!(
      out.contains("Book / see more: https://www.google.com/travel/flights/search?tfs="),
      "{out}"
    );
  }

  #[test]
  #[ignore = "queries the live Google Flights website"]
  fn live_cheap_dates() {
    let args = format!(
      r#"{{"from": "KIX", "to": "NRT", "from-date": "{}", "to-date": "{}"}}"#,
      date_in(30),
      date_in(33)
    );
    let (code, out, err) = otter(&["tool", &tool("cheap-dates.otr"), &args]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("Cheapest: "), "{out}");
  }
}

// Scripts may be named `.otr` (preferred), `.otter` or `.shs`: nothing
// picks or filters an extension, and an include names its file in full.

#[test]
fn every_extension_checks_runs_and_includes_the_others() {
  script("ext-base.shs", "@const(base 20)\n");
  script(
    "ext-twice.otter",
    "@fn(Twice input: Int output: Int params: {} { Math.Multiply(2) })\n",
  );
  script("ext-two.otr", "@const(two 2)\n");
  for ext in ["otr", "otter", "shs"] {
    let file = script(
      &format!("ext-main.{ext}"),
      "@include(\"ext-base.shs\")\n@include(\"ext-twice.otter\")\n@include(\"ext-two.otr\")\n@base | Twice | Add(@two)\n",
    );
    let (code, out, err) = otter(&["check", &file]);
    assert_eq!(code, 0, "{ext}: {out}{err}");
    let (code, out, err) = otter(&["run", &file]);
    assert_eq!((code, out.as_str()), (0, "root: 42\n"), "{ext}: {err}");
  }
  // A problem in an included file is located in it, whatever its name.
  script("ext-bad.otter", "\"a\" | Add(1)\n");
  let file = script("ext-includes-bad.otr", "@include(\"ext-bad.otter\")\n");
  let (code, _, err) = otter(&["check", &file]);
  assert_eq!(code, 1);
  assert!(err.contains("ext-bad.otter:1:"), "{err}");
}

/// `Db.Query` from the command line, and the FTS5 example tool
/// (examples/tools/notes-search), on a WAL database another connection
/// holds open and writes.
#[cfg(feature = "sqlite")]
mod sqlite {
  use std::process::Command;

  fn notes_db(dir: &std::path::Path) -> rusqlite::Connection {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("notes.db");
    let _ = std::fs::remove_file(&path);
    let conn = rusqlite::Connection::open(&path).unwrap();
    let mode: String = conn
      .pragma_update_and_check(None, "journal_mode", "wal", |r| r.get(0))
      .unwrap();
    assert_eq!(mode, "wal");
    conn
      .execute_batch(
        "CREATE VIRTUAL TABLE notes_fts USING fts5(title, body);
         INSERT INTO notes_fts VALUES ('Trip to Kyoto', 'We booked the ryokan near the station.');
         INSERT INTO notes_fts VALUES ('Groceries', 'Milk, eggs and green tea.');
         INSERT INTO notes_fts VALUES ('Kyoto again', 'Temples in the rain, then more green tea.');",
      )
      .unwrap();
    conn
  }

  fn otter_in(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_otter"))
      .args(args)
      .current_dir(dir)
      .output()
      .unwrap();
    (
      out.status.code().unwrap_or(-1),
      String::from_utf8_lossy(&out.stdout).into_owned(),
      String::from_utf8_lossy(&out.stderr).into_owned(),
    )
  }

  fn dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("otter-cli-{}-{name}", std::process::id()))
  }

  #[test]
  fn run_reads_an_fts5_match_from_a_wal_database() {
    let dir = dir("sqlite-run");
    let writer = notes_db(&dir);
    // A write in progress: the query sees the last commit.
    writer
      .execute_batch("BEGIN IMMEDIATE; INSERT INTO notes_fts VALUES ('Draft', 'green tea draft');")
      .unwrap();
    std::fs::write(
      dir.join("search.otr"),
      r#"["green tea"] | Db.Query("SELECT title FROM notes_fts WHERE notes_fts MATCH ? ORDER BY title" "notes.db") = rows
rows | Count | Log("matches")
rows.0.title | ExpectString | Log("first")
"#,
    )
    .unwrap();
    let (code, out, err) = otter_in(&dir, &["run", "search.otr"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("matches: 2"), "{out}");
    assert!(out.contains("first: Groceries"), "{out}");
    writer.execute_batch("COMMIT").unwrap();
    let (code, out, err) = otter_in(&dir, &["run", "search.otr"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("matches: 3"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
  }

  #[test]
  fn the_notes_search_tool_finds_matches() {
    let dir = dir("sqlite-tool");
    let _writer = notes_db(&dir);
    let tool = format!(
      "{}/../../examples/tools/notes-search/search-notes.otr",
      env!("CARGO_MANIFEST_DIR")
    );
    let (code, out, err) = otter_in(&dir, &["tool", &tool]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with(r#"{"name":"search_notes","#), "{out}");
    assert!(out.contains(r#""required":["query"]"#), "{out}");

    let (code, out, err) = otter_in(&dir, &["tool", &tool, r#"{"query": "green tea"}"#]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("2 note(s) match green tea:\n"), "{out}");
    assert!(
      out.contains("Groceries: Milk, eggs and [green] [tea]."),
      "{out}"
    );
    assert!(out.contains("Kyoto again: "), "{out}");

    let (code, out, err) = otter_in(&dir, &["tool", &tool, r#"{"query": "kyoto", "limit": 1}"#]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("1 note(s) match kyoto:\n"), "{out}");
    let (code, out, _) = otter_in(&dir, &["tool", &tool, r#"{"query": "sushi"}"#]);
    assert_eq!((code, out.as_str()), (0, "No notes match sushi.\n"));
    let (code, _, err) = otter_in(&dir, &["tool", &tool, "{}"]);
    assert_eq!(code, 1);
    assert!(err.contains("query is required"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
  }
}

#[test]
fn tools_load_from_every_extension() {
  for ext in ["otr", "otter", "shs"] {
    let file = script(&format!("greet-ext.{ext}"), GREET_TOOL);
    let (code, out, err) = otter(&["tool", &file]);
    assert_eq!(code, 0, "{ext}: {err}");
    assert!(out.starts_with(r#"{"name":"greet","#), "{ext}: {out}");
    let (code, out, err) = otter(&["tool", &file, r#"{"name": "Ann"}"#]);
    assert_eq!((code, out.as_str()), (0, "Hello, Ann!\n"), "{ext}: {err}");
  }
}

#[test]
fn watch_follows_includes_across_extensions() {
  let lib = script("watch-ext-lib.otter", "@const(v 41)\n");
  script("watch-ext-more.shs", "@const(w 0)\n");
  let file = script(
    "watch-ext.otr",
    "@include(\"watch-ext-lib.otter\")\n@include(\"watch-ext-more.shs\")\n@v | Add(@w)\n",
  );
  let mut watch = Watch::start(&file);
  watch.wait_for("root: 41");
  std::fs::write(&lib, "@const(v 42)\n").unwrap();
  watch.wait_for("root: 42");
  watch.send("q");
  assert!(watch.exits_cleanly());
}

/// `@if` decides with script arguments: `check --json` lists the decision,
/// the untaken branch may name what this build lacks, and a watched
/// program follows the files its taken branch includes (it reloads when
/// one changes, deciding again).
#[test]
fn if_decides_with_script_arguments_and_watches_the_taken_includes() {
  let lib = script("if-lib.otr", "@const(v 41)\n");
  let file = script(
    "if.otr",
    "@const(cap false ignore-redefined: true)\n@if(@cap { Not.Here(reward: 1) } { @include(\"if-lib.otr\") @v })\n",
  );
  let (code, out, err) = otter(&["check", "--json", &file]);
  assert_eq!(code, 0, "{out}{err}");
  assert!(
    out.contains(&format!(
      r#""conditionals":[{{"file":"{file}","line":2,"column":1,"value":false,"branch":"else","taken":{{"line":2,"column":34}}}}]"#
    )),
    "{out}"
  );
  let (code, out, err) = otter(&["run", &file]);
  assert_eq!((code, out.as_str()), (0, "root: 41\n"), "{err}");
  let (code, _, err) = otter(&["check", &file, "cap:true"]);
  assert_eq!(code, 1);
  assert!(err.contains("unknown shard `Not.Here`"), "{err}");
  let mut watch = Watch::start(&file);
  watch.wait_for("root: 41");
  std::fs::write(&lib, "@const(v 42)\n").unwrap();
  watch.wait_for("root: 42");
  watch.send("q");
  assert!(watch.exits_cleanly());
}

#[cfg(all(unix, feature = "shell"))]
#[test]
fn shell_and_process_shards_run_from_cli() {
  let (code, out, err) = otter(&["describe", "Process.Run"]);
  assert_eq!(code, 0, "{err}");
  assert!(out.contains("\"name\":\"Process.Run\""), "{out}");

  let (code, out, err) = otter(&["describe", "Shell.Open"]);
  assert_eq!(code, 0, "{err}");
  assert!(out.contains("Shell.Session"), "{out}");

  let file = script(
    "shell-script.otr",
    r#"
Process.Shell("printf '%s' 'one-shot'") = a
Shell.Open() = s
"export GREET=hello" | Shell.Exec(s)
"printf '%s' \"$GREET\"" | Shell.Exec(s) | .output = b
Shell.Close(s)
[a b] | String.Join(" + ")
"#,
  );
  let (code, out, err) = otter(&["run", &file]);
  assert_eq!(
    (code, out.as_str()),
    (0, "root: \"one-shot + hello\"\n"),
    "{err}"
  );
}

#[cfg(all(unix, feature = "shell"))]
#[test]
fn otter_tool_excludes_shell_by_default_and_allows_with_opt_in() {
  let tool_src = r#"
@fn(RunCmd input: {input: {} env: {} working-dir: String} output: String params: {} {
  input.input.cmd | If({IsString} {ExpectString} {"" | Fail}) = c
  Process.Shell(c)
})
{
  definition: {
    name: "shell-test"
    description: "runs a command"
    parameters: {type: "object" properties: {cmd: {type: "string"}} required: ["cmd"]}
  }
  use: "RunCmd"
}
"#;
  let file = script("shell-tool.otr", tool_src);

  // Default `otter tool` must reject Process.* / Shell.* so tool calls keep
  // their FsAccess::within confinement.
  let (code, _, err) = otter(&["tool", &file]);
  assert_eq!(code, 1, "expected tool load failure without --allow-shell");
  assert!(err.contains("unknown shard `Process.Shell`"), "{err}");

  // Explicit opt-in succeeds.
  let (code, out, err) = otter(&["tool", "--allow-shell", &file, r#"{"cmd":"printf ok"}"#]);
  assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");
}

#[cfg(all(unix, feature = "shell"))]
#[test]
fn sigint_to_otter_run_kills_spawned_process_group() {
  use std::process::Stdio;
  use std::time::{Duration, Instant};

  let pid_file =
    std::env::temp_dir().join(format!("otter-cli-sigint-child-{}.pid", std::process::id()));
  let _ = std::fs::remove_file(&pid_file);
  let file = script(
    "sigint-shell.otr",
    &format!(
      "Process.Shell(\"echo $$ > '{}'; exec sleep 30\")\n",
      pid_file.display()
    ),
  );
  let mut child = Command::new(env!("CARGO_BIN_EXE_otter"))
    .args(["run", &file])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .unwrap();

  // Wait for the grandchild shell to write its pid.
  let deadline = Instant::now() + Duration::from_secs(5);
  let child_pid: i32 = loop {
    if let Ok(text) = std::fs::read_to_string(&pid_file)
      && let Ok(pid) = text.trim().parse::<i32>()
    {
      break pid;
    }
    assert!(Instant::now() < deadline, "child did not write pid file");
    std::thread::sleep(Duration::from_millis(20));
  };

  // Send SIGINT to the `otter run` process itself.
  let otter_pid = child.id().to_string();
  let status = Command::new("kill")
    .args(["-INT", &otter_pid])
    .status()
    .unwrap();
  assert!(status.success());

  // `otter run` must exit promptly with a non-zero interrupt status and must
  // have killed the child process group.
  let wait_deadline = Instant::now() + Duration::from_secs(5);
  let exit = loop {
    if let Some(status) = child.try_wait().unwrap() {
      break status;
    }
    assert!(
      Instant::now() < wait_deadline,
      "otter run did not exit on SIGINT"
    );
    std::thread::sleep(Duration::from_millis(20));
  };
  assert!(
    !exit.success(),
    "interrupted otter run must exit non-zero, got {exit}"
  );

  let kill_check_deadline = Instant::now() + Duration::from_secs(2);
  loop {
    let alive = Command::new("kill")
      .args(["-0", &child_pid.to_string()])
      .stdout(Stdio::null())
      .stderr(Stdio::null())
      .status()
      .unwrap()
      .success();
    if !alive {
      break;
    }
    assert!(
      Instant::now() < kill_check_deadline,
      "spawned child {child_pid} survived SIGINT to otter run"
    );
    std::thread::sleep(Duration::from_millis(20));
  }
}

#[cfg(all(unix, feature = "shell"))]
#[test]
fn cli_sandbox_flags_ratchet_and_tool_confinement() {
  if !otter_shell::os_sandbox_supported() {
    return;
  }

  let (code, out, err) = otter(&["describe", "Process.Sandbox"]);
  assert_eq!(code, 0, "{err}");
  assert!(out.contains("\"name\":\"Process.Sandbox\""), "{out}");

  let base = std::env::temp_dir().join(format!("otter-cli-sbx-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&base);
  let work = base.join("work");
  let outside = base.join("outside");
  std::fs::create_dir_all(&work).unwrap();
  std::fs::create_dir_all(&outside).unwrap();
  let work = std::fs::canonicalize(&work).unwrap();
  let outside = std::fs::canonicalize(&outside).unwrap();

  let secret = outside.join("secret.txt");
  std::fs::write(&secret, "top-secret\n").unwrap();

  let otter_in = |dir: &std::path::Path, args: &[&str]| -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_otter"))
      .current_dir(dir)
      .args(args)
      .output()
      .unwrap();
    (
      out.status.code().unwrap_or(-1),
      String::from_utf8_lossy(&out.stdout).into_owned(),
      String::from_utf8_lossy(&out.stderr).into_owned(),
    )
  };

  // 1) `otter run --sandbox` allows writes inside cwd and blocks writes outside.
  let in_work = work.join("in.txt");
  let in_outside = outside.join("out.txt");
  let sbx_script = work.join("sbx.otr");
  std::fs::write(
    &sbx_script,
    format!(
      "none | Process.Shell(\"echo ok > '{}'\")\n\
       none | Process.Shell(\"echo nope > '{}'\" full: true) = res\n\
       res.ok\n",
      in_work.display(),
      in_outside.display()
    ),
  )
  .unwrap();
  let (code, out, err) = otter_in(&work, &["run", "--sandbox", sbx_script.to_str().unwrap()]);
  assert_eq!((code, out.as_str()), (0, "root: false\n"), "{err}");
  assert_eq!(std::fs::read_to_string(&in_work).unwrap().trim(), "ok");
  assert!(!in_outside.exists());

  // 2) `otter run --sandbox-ro` blocks writes even inside cwd.
  let ro_file = work.join("ro.txt");
  let ro_script = work.join("ro.otr");
  std::fs::write(
    &ro_script,
    format!(
      "none | Process.Shell(\"echo nope > '{}'\" full: true) = res\nres.ok\n",
      ro_file.display()
    ),
  )
  .unwrap();
  let (code, out, err) = otter_in(&work, &["run", "--sandbox-ro", ro_script.to_str().unwrap()]);
  assert_eq!((code, out.as_str()), (0, "root: false\n"), "{err}");
  assert!(!ro_file.exists());

  // 3) `otter run --sandbox-deny-read` blocks reading the secret file.
  let deny_script = work.join("deny.otr");
  std::fs::write(
    &deny_script,
    format!(
      "none | Process.Run(\"cat\" args: [\"{}\"] full: true) = res\nres.ok\n",
      secret.display()
    ),
  )
  .unwrap();
  let (code, out, err) = otter_in(
    &work,
    &[
      "run",
      "--sandbox-ro",
      "--sandbox-deny-read",
      secret.to_str().unwrap(),
      deny_script.to_str().unwrap(),
    ],
  );
  assert_eq!((code, out.as_str()), (0, "root: false\n"), "{err}");

  // 4) Conflicting flags fail cleanly.
  let (code, _, err) = otter_in(
    &work,
    &[
      "run",
      "--sandbox-ro",
      "--sandbox-write",
      work.to_str().unwrap(),
      ro_script.to_str().unwrap(),
    ],
  );
  assert_eq!(code, 2);
  assert!(err.contains("--sandbox-ro"), "{err}");

  // 5) In-script `Process.Sandbox(...)` works out of the box under `otter run`.
  let ratchet_out = outside.join("ratchet-escape.txt");
  let ratchet_script = work.join("ratchet.otr");
  std::fs::write(
    &ratchet_script,
    format!(
      "Process.Sandbox(true)\n\
       none | Process.Shell(\"echo nope > '{}'\" full: true) = res\n\
       res.ok\n",
      ratchet_out.display()
    ),
  )
  .unwrap();
  let (code, out, err) = otter_in(&work, &["run", ratchet_script.to_str().unwrap()]);
  assert_eq!((code, out.as_str()), (0, "root: false\n"), "{err}");
  assert!(!ratchet_out.exists());

  // 6) `otter tool --allow-shell` confines writes to working_dir automatically,
  //    and `--sandbox-ro` makes it read-only.
  let tool_file = work.join("shell-sbx-tool.otr");
  std::fs::write(
    &tool_file,
    r#"
@fn(RunCmd input: {input: {} env: {} working-dir: String} output: String params: {} {
  input.input.cmd | If({IsString} {ExpectString} {"" | Fail}) = c
  none | Process.Shell(c full: true) = r
  r.ok | If({ExpectBool} {"ok"} {"blocked"})
})
{
  definition: {
    name: "shell-sbx-test"
    description: "runs a command"
    parameters: {type: "object" properties: {cmd: {type: "string"}} required: ["cmd"]}
  }
  use: "RunCmd"
}
"#,
  )
  .unwrap();
  let tool_in_work = work.join("tool-ok.txt");
  let tool_outside = outside.join("tool-escape.txt");
  let (code, out, err) = otter_in(
    &work,
    &[
      "tool",
      "--allow-shell",
      tool_file.to_str().unwrap(),
      &format!(r#"{{"cmd":"echo ok > '{}'"}}"#, tool_in_work.display()),
    ],
  );
  assert_eq!((code, out.as_str()), (0, "ok\n"), "{err}");
  assert!(tool_in_work.exists());

  let (code, out, err) = otter_in(
    &work,
    &[
      "tool",
      "--allow-shell",
      tool_file.to_str().unwrap(),
      &format!(r#"{{"cmd":"echo nope > '{}'"}}"#, tool_outside.display()),
    ],
  );
  assert_eq!((code, out.as_str()), (0, "blocked\n"), "{err}");
  assert!(!tool_outside.exists());

  let tool_ro = work.join("tool-ro.txt");
  let (code, out, err) = otter_in(
    &work,
    &[
      "tool",
      "--allow-shell",
      "--sandbox-ro",
      tool_file.to_str().unwrap(),
      &format!(r#"{{"cmd":"echo nope > '{}'"}}"#, tool_ro.display()),
    ],
  );
  assert_eq!((code, out.as_str()), (0, "blocked\n"), "{err}");
  assert!(!tool_ro.exists());

  let _ = std::fs::remove_dir_all(&base);
}

/// What the README shows is what is in the files it names, and does what it
/// says.
#[test]
fn the_readme_tells_the_truth() {
  let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
  let read = |file: &str| std::fs::read_to_string(format!("{root}/{file}")).unwrap();
  let readme = read("README.md");
  assert!(readme.contains(&read("examples/quotes.otr")));
  let embed = readme.split("```rust\n").nth(1).unwrap();
  let embed = embed.split("```").next().unwrap();
  assert!(read("crates/otter-lang/examples/embed.rs").contains(embed));
  let (code, out, err) = otter(&["run", &format!("{root}/examples/quotes.otr")]);
  assert_eq!(code, 0, "{err}");
  assert!(format!("{out}{err}").contains("Total: 3260"), "{out}{err}");
  let typo = read("examples/quotes.otr").replace("line.units)", "line.unit)");
  let (code, out, err) = otter(&["check", &script("quotes.otr", &typo)]);
  assert_eq!(code, 1);
  let shown = readme.split("quotes.otr:7:24: ").nth(1).unwrap();
  let shown = shown.split("```").next().unwrap();
  assert!(format!("{out}{err}").contains(shown), "{out}{err}");
}

/// The public benchmark's programs compile, and each has its counterparts.
#[test]
fn the_benchmark_programs_compile() {
  let programs = concat!(env!("CARGO_MANIFEST_DIR"), "/../../bench/external");
  let mut count = 0;
  for file in std::fs::read_dir(format!("{programs}/otr")).unwrap() {
    let path = file.unwrap().path();
    let (code, out, err) = otter(&["check", path.to_str().unwrap()]);
    assert_eq!(code, 0, "{}: {out}{err}", path.display());
    let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
    for language in ["lua", "py"] {
      let other = format!("{programs}/{language}/{name}.{language}");
      let there = std::path::Path::new(&other).exists();
      assert!(there || name == "b3_string_ops_join", "{other}");
    }
    count += 1;
  }
  assert!(count > 30);
}
