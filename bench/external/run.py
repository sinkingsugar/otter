#!/usr/bin/env python3
"""Times the programs of this directory in Otter and beside it (README.md).

  run.py                                        what is found, a table
  run.py --cpu 4 --out results/NAME.json        pinned to a core, samples kept
  run.py --otter flags=PATH --otter plain=PATH  two builds of Otter
  run.py --shards PATH                          Shards 1.x too
  run.py --publish results/NAME.json            its tables into the documents

A program does its work twice in one process and times itself; a sample is
the second time. A round runs every program once in every language, in an
order drawn anew. The table shows medians over the rounds. Results are
compared across languages, and one that differs fails the run.
"""
import argparse, datetime, json, os, platform, random, re, shutil, statistics, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
REFERENCES = HERE / "references"
DIRECTORY = {"lua": "lua", "luau": "lua", "luajit-off": "lua", "luajit": "lua", "python": "py", "shards": "shs"}
NAMES = {
  "otter": "Otter", "plain": "Otter, no flags", "lua": "Lua 5.5", "luau": "Luau", "luajit-off": "LuaJIT, `-joff`",
  "python": "Python", "shards": "Shards 1.x", "wasmi": "wasmi", "luajit": "LuaJIT, native",
}
WASM = ["b1_fibonacci", "b2_insert", "b3_string_ops", "b7_pure_math"]
# What a program does, for the published tables: its title, and the rows of
# the short table in the main README.
TITLES = {
  "b1_fibonacci": "recursive Fibonacci of 30",
  "b2_dict_ops": "10,000 keys added, looked up, walked",
  "b2_insert": "10,000 keys added and looked up",
  "b3_string_ops": "text built, split, changed",
  "b3_string_ops_join": "the same, by `String.Join`",
  "b4_structured_read_write": "record fields set, with conversions",
  "b5_pure_conversions": "numbers to text and back",
  "b6_pure_dict_access": "record fields set and read",
  "b7_pure_math": "a million rounds of arithmetic",
  "c1_calls": "a million small calls with a branch",
  "c2_mutual": "mutual recursion",
  "c3_tak": "Takeuchi's function",
  "c4_text_tree": "recursion that builds text",
  "c5_split_sum": "a sequence summed by halves",
  "d1_mutual": "mutual recursion, 200 deep",
  "d2_float_fibonacci": "Fibonacci on floats",
  "d3_deep_sum": "a sum 250 calls deep",
  "d4_shallow_calls": "a million one-step calls",
  "d5_record_five": "a record of five fields",
  "e1_four_parameters": "a function of four parameters",
  "e2_tail_walk": "a call in the last place, 192 deep",
  "e3_sequence_fold": "a sequence passed down a recursion",
  "e4_nested_record": "a record in a record, made anew",
  "e5_table_64_keys": "64 keys, made as text and looked up",
  "e6_split_numbers": "a line written, split, read",
  "e7_map_filter_reduce": "Map, Filter, Reduce over 12 numbers",
  "e8_accounts": "a balance charged or filled up",
  "f1_word_count": "words counted",
  "f2_filter_table": "a table made, filtered, looked up",
  "f3_record_list": "a list of records walked",
  "f4_record_snapshot": "a record copied, then changed",
}
SHORT = ["b1_fibonacci", "b2_insert", "b3_string_ops", "b4_structured_read_write", "b7_pure_math", "e4_nested_record", "e8_accounts", "f1_word_count", "f3_record_list"]


def output(command):
  try:
    r = subprocess.run(command, capture_output=True, text=True, timeout=60)
    return ((r.stdout or r.stderr).strip().splitlines() or [""])[0]
  except OSError:
    return ""


def engines(a):
  """Each language found: its command, and its version."""
  found = {}
  builds = a.otter or [f"otter={ROOT / 'target/release/otter'}"]
  for build in builds:
    label, path = build.split("=", 1)
    found[label] = ([path, "run"], "")
  for label, command, version in [
    ("lua", [a.lua], [a.lua, "-v"]),
    ("luau", [a.luau], None),
    ("luajit-off", [a.luajit, "-joff"], [a.luajit, "-v"]),
    ("python", [a.python], [a.python, "--version"]),
    ("luajit", [a.luajit], [a.luajit, "-v"]),
  ]:
    if shutil.which(command[0]):
      found[label] = (command, output(version) if version else "Luau 0.748, -O2, no native code")
    else:
      print(f"no {label} ({command[0]}): left out", file=sys.stderr)
  if (REFERENCES / "bench-wasmi").exists():
    found["wasmi"] = ([str(REFERENCES / "bench-wasmi"), str(REFERENCES / "programs.wasm")], "wasmi 2.0.6, programs by rustc -O")
  else:
    print("no wasmi: left out (references.sh builds it)", file=sys.stderr)
  if a.shards:
    found["shards"] = ([a.shards], a.shards_version)
  return found


def script(label, name):
  if label == "wasmi":
    return name if name in WASM else None
  file = HERE / DIRECTORY.get(label, "otr") / f"{name}.{DIRECTORY.get(label, 'otr')}"
  if label.startswith("luajit") and file.exists() and re.search(r"[^:/]//", file.read_text()):
    return None  # Lua 5.1 has no `//`.
  return str(file) if file.exists() else None


def once(command):
  r = subprocess.run(command, capture_output=True, text=True, timeout=300)
  text = r.stdout + r.stderr
  times = [float(t) for t in re.findall(r"Time: ([0-9.eE+-]+)s", text)]
  if r.returncode or len(times) != 2 or re.search(r"\berror\b", text, re.I):
    raise RuntimeError(f"exit {r.returncode}: {text[-300:]}")
  results = {float(n) for n in re.findall(r"Result: ([0-9.eE+-]+)", text)}
  if len(results) > 1:
    raise RuntimeError(f"its two runs differ: {results}")
  return times[1] * 1e3, results.pop() if results else None


def measure(a):
  found, broken = engines(a), []
  names = [n for n in TITLES if re.search(a.only, n)]
  todo = [(n, label, script(label, n)) for n in names for label in found]
  todo = [t for t in todo if t[2]]
  samples = {n: {} for n in names}
  answers, loads = {n: {} for n in names}, []
  pin = ["taskset", "-c", str(a.cpu)] if a.cpu is not None else []
  order = random.Random(748)
  load = lambda: os.getloadavg()[0]
  for round_ in range(a.rounds):
    order.shuffle(todo)
    for name, label, file in todo:
      while load() >= a.max_load:
        time.sleep(2)
      try:
        ms, answer = once([*pin, *found[label][0], file])
      except (RuntimeError, subprocess.TimeoutExpired) as e:
        broken.append(f"{name} {label}: {e}")
        continue
      samples[name].setdefault(label, []).append(ms)
      answers[name].setdefault(answer, set()).add(label)
      loads.append(load())
    print(f"round {round_ + 1} of {a.rounds}, load {load():.2f}", file=sys.stderr, flush=True)
  for name, by in answers.items():
    if len([x for x in by if x is not None]) > 1:
      broken.append(f"{name}: results differ: {by}")
  cpu = platform.processor() or platform.machine()
  if os.path.exists("/proc/cpuinfo"):
    cpu = next((l.split(":")[1].strip() for l in open("/proc/cpuinfo") if "model name" in l), cpu)
  git = lambda *c: output(["git", "-C", str(ROOT), *c])
  return {
    "date": datetime.date.today().isoformat(),
    "commit": git("rev-parse", "HEAD"),
    "changed": bool(git("status", "--porcelain", "--untracked-files=no", "--", "crates", "bench/external/otr", ".cargo")),
    "cpu": cpu, "system": f"{platform.system()} {platform.machine()}", "pinned": a.cpu is not None,
    "rustc": output(["rustc", "--version"]),
    "versions": {label: version for label, (_, version) in found.items() if version},
    "rounds": a.rounds, "load": [min(loads), statistics.median(loads), max(loads)],
    "broken": broken, "samples_ms": samples,
  }


def median(d, name, label):
  s = d["samples_ms"][name].get(label)
  return statistics.median(s) if s else None


def table(d, names, labels):
  """The labels' medians, and which interpreters are ahead of Otter by more
  than 3 %. LuaJIT's native code is no interpreter and is not among them."""
  text = lambda v: "" if v is None else f"{v:.3g}" if v < 100 else f"{v:.0f}"
  lines = ["| Program | " + " | ".join(NAMES.get(l, l) for l in labels) + " | Ahead of Otter |", "|---|" + "---:|" * len(labels) + "---|"]
  for n in names:
    row = {l: median(d, n, l) for l in labels}
    if row["otter"] is None:
      continue
    ahead = [l for l in labels if l in NAMES and l not in ("otter", "plain", "luajit") and row[l] and row[l] * 1.03 < row["otter"]]
    ahead.sort(key=lambda l: row[l])
    times = lambda x: f"{x:.2f}×" if x < 1.1 else f"{x:.1f}×"
    told = ", ".join(f"{NAMES[l]} {times(row['otter'] / row[l])}" for l in ahead)
    lines.append(f"| {TITLES[n]} | " + " | ".join(text(row[l]) for l in labels) + f" | {told} |")
  return "\n".join(lines)


def put(file, mark, text):
  s = file.read_text()
  begin, end = f"<!-- {mark} -->", f"<!-- end {mark} -->"
  if begin not in s or end not in s:
    sys.exit(f"{file}: no {begin} ... {end}")
  file.write_text(s.split(begin)[0] + begin + "\n" + text + "\n" + end + s.split(end, 1)[1])


def publish(path):
  d = json.loads(Path(path).read_text())
  if d["broken"] or d["changed"]:
    sys.exit("not published: a program failed, or the tree was not the commit's")
  labels = [l for l in NAMES if any(l in s for s in d["samples_ms"].values())]
  names = list(d["samples_ms"])
  count = lambda l: (
    sum(1 for n in names if median(d, n, l) and median(d, n, "otter") * 1.03 < median(d, n, l)),
    sum(1 for n in names if median(d, n, l) and median(d, n, l) * 1.03 < median(d, n, "otter")),
    sum(1 for n in names if median(d, n, l)))
  others = [l for l in labels if l not in ("otter", "plain")]
  score = "\n".join(["| Beside | Otter ahead | behind | within 3 % | programs |", "|---|---:|---:|---:|---:|"] + [
    f"| {NAMES[l]} | {w} | {b} | {n - w - b} | {n} |" for l in others for w, b, n in [count(l)]])
  low, middle, high = d["load"]
  said = (f"Commit `{d['commit'][:7]}`, {d['date']}, {d['cpu']}, {d['system']}, one core; medians of {d['rounds']} rounds, "
          f"warm, in ms; load average {low:.2f} to {high:.2f}, {middle:.2f} in the middle. "
          f"Raw samples: [`{Path(path).name}`](../bench/external/results/{Path(path).name}).")
  short_ = lambda v: re.split(r"\s+(?:Copyright|--)", v)[0]
  versions = "; ".join(f"{NAMES[l]}: {short_(v)}" for l, v in d["versions"].items() if l != "luajit")
  put(ROOT / "docs/benchmarks.md", "all", f"{said}\n\n{versions}; Otter: {d['rustc']}.\n\n{table(d, names, labels)}\n\n{score}")
  short = [l for l in ("otter", "lua", "luau", "luajit-off", "python", "wasmi") if l in labels]
  put(ROOT / "README.md", "short", table(d, SHORT, short))


def main():
  p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
  p.add_argument("--otter", action="append", metavar="LABEL=PATH", help="a build of Otter; more than once for more")
  p.add_argument("--lua", default="lua")
  p.add_argument("--luajit", default="luajit")
  p.add_argument("--luau", default=str(REFERENCES / "luau"))
  p.add_argument("--python", default="python3")
  p.add_argument("--shards", help="a Shards 1.x binary")
  p.add_argument("--shards-version", default="Shards 1.x", help="what to call it")
  p.add_argument("--rounds", type=int, default=9)
  p.add_argument("--cpu", type=int, help="pin to this core (taskset, Linux)")
  p.add_argument("--max-load", type=float, default=float("inf"), help="wait while the load average is at or above this")
  p.add_argument("--only", default="", help="a regular expression on the programs' names")
  p.add_argument("--out", type=Path)
  p.add_argument("--publish", type=Path, metavar="RESULTS", help="write the tables of RESULTS into the documents, and stop")
  a = p.parse_args()
  if a.publish:
    return publish(a.publish)
  d = measure(a)
  labels = [l for l in [*NAMES, *(b.split("=")[0] for b in a.otter or [])] if any(l in s for s in d["samples_ms"].values())]
  labels = list(dict.fromkeys(labels))
  if "otter" in labels:
    print(table(d, list(d["samples_ms"]), labels))
  else:
    for n in d["samples_ms"]:
      print(n, *(f"{l} {median(d, n, l):.3f}" for l in labels if median(d, n, l)))
  for b in d["broken"]:
    print("BROKEN", b)
  if a.out:
    a.out.write_text(json.dumps(d, indent=1) + "\n")
  sys.exit(bool(d["broken"]))


main()
