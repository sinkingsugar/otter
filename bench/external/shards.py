#!/usr/bin/env python3
"""What `run.py` has no row for: many instances, deep waits and long chains,
in Otter and Shards 1.x, by the harnesses of `bench/shards-1x` and
`bench/vm-execution`; and what a work limit costs Otter.

  shards.py --shards PATH --cpu 4 --out results/DATE-shards.json
  shards.py --publish results/DATE-shards.json    into docs/benchmarks.md

Needs release builds of the examples:
  cargo build --release -p otter-core --example bench_instances --example bench_depth
  cargo build --release -p otter-lang --example bench_budget
"""
import argparse, csv, json, os, random, re, statistics, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
EXAMPLES = ROOT / "target/release/examples"
CHAINS = {"add-int": "add an Int", "add-float": "add a Float", "add-float4": "add a vector of four",
          "take-seq": "take an element", "take-table": "take a field", "do-int": "call a function",
          "push-shared-seq": "push onto a sequence something else holds"}


def lines(command, pin):
  r = subprocess.run([*pin, *map(str, command)], capture_output=True, text=True, timeout=1800, check=True)
  return (r.stdout + r.stderr).splitlines()


def ns(line):
  return float(re.search(r"ns_per_instance_tick=([0-9.]+)", line)[1])


def measure(a):
  pin = ["taskset", "-c", str(a.cpu)] if a.cpu is not None else []
  found, loads = {}, []
  add = lambda row, engine, v: found.setdefault(row, {}).setdefault(engine, []).append(v)
  for round_ in range(a.rounds):
    loads.append(os.getloadavg()[0])
    for line in lines([ROOT / "bench/shards-1x/run.sh", a.shards, 1], pin):
      if "ns_per_instance_tick" in line:
        depth = re.search(r"depth=(\d+)", line)
        add(f"depth {depth[1]}" if depth else f"instances {re.search(r'instances=(\d+)', line)[1]}", "shards", ns(line))
    for n in (100, 1000, 10000):
      add(f"instances {n}", "otter", ns(lines([EXAMPLES / "bench_instances", n], pin)[0]))
    for line in lines([EXAMPLES / "bench_depth", "--progress"], pin):
      if "phase=progress" in line:
        add(f"depth {re.search(r'depth=(\d+)', line)[1]}", "otter", ns(line))
    print(f"instances and depth, round {round_ + 1} of {a.rounds}", file=sys.stderr)
  with tempfile.TemporaryDirectory() as tmp:
    out = Path(tmp) / "vm"
    cpu = ["--cpu", str(a.cpu)] if a.cpu is not None else []
    subprocess.run([sys.executable, ROOT / "bench/vm-execution/run.py", a.shards, "--otter", ROOT / "target/release/otter",
                    "--out", out, "--cases", *CHAINS, *cpu], check=True, stdout=sys.stderr)
    for row in csv.DictReader(open(out / "summary.csv")):
      add(f"{row['case']} {row['width']}", "shards" if row["engine"] == "1x" else "otter", float(row["median_ns"]))
  limit = {}
  programs = sorted((HERE / "otr").glob("*.otr"))
  todo = [(p, how) for p in programs for how in ("plain", "budget")]
  order = random.Random(748)
  for round_ in range(a.rounds):
    order.shuffle(todo)
    for program, how in todo:
      text = "\n".join(lines([EXAMPLES / "bench_budget", program, how], pin))
      limit.setdefault(program.stem, {}).setdefault(how, []).append(float(re.findall(r"Time: ([0-9.eE+-]+)s", text)[1]) * 1e3)
    loads.append(os.getloadavg()[0])
    print(f"limit, round {round_ + 1} of {a.rounds}", file=sys.stderr)
  git = lambda *c: subprocess.run(["git", "-C", str(ROOT), *c], capture_output=True, text=True).stdout.strip()
  return {"commit": git("rev-parse", "HEAD"), "changed": bool(git("status", "--porcelain", "--untracked-files=no", "--", "crates")),
          "date": time.strftime("%Y-%m-%d"), "shards": a.shards_version, "rounds": a.rounds,
          "load": [min(loads), max(loads)], "ns": found, "limit_ms": limit}


def publish(path):
  d = json.loads(path.read_text())
  if d["changed"]:
    sys.exit("not published: the tree was not the commit's")
  middle = lambda row, engine: statistics.median(d["ns"][row][engine])
  number = lambda v: f"{v:.3g}" if v < 100 else f"{v:,.0f}"
  def row(title, key):
    o, s = middle(key, "otter"), middle(key, "shards")
    who = "within 3 %" if max(o, s) < 1.03 * min(o, s) else f"Otter {s / o:.1f}×" if o < s else f"**Shards 1.x {o / s:.1f}×**"
    return f"| {title} | {number(o)} | {number(s)} | {who} |"
  said = (f"Commit `{d['commit'][:7]}`, {d['date']}, {d['shards']}, the same machine and core; medians of {d['rounds']} rounds; "
          f"load average {d['load'][0]:.2f} to {d['load'][1]:.2f}. Raw numbers: [`{path.name}`](../bench/external/results/{path.name}).")
  table = [said, "", "| ns for each instance and tick | Otter | Shards 1.x | Ahead |", "|---|---:|---:|---|"]
  table += [row(f"{int(n):,} instances with a little work each", f"instances {n}") for n in (100, 1000, 10000)]
  table += [row(f"a wait inside {n} nested call{'s' * (n > 1)} taken up again", f"depth {n}") for n in (1, 4, 16, 32)]
  table += ["", "| ns for a chain, by its length | Otter | Shards 1.x | Ahead |", "|---|---:|---:|---|"]
  table += [row(f"{what}, {n} times", f"{case} {n}") for case, what in CHAINS.items() for n in (8, 64, 256) if f"{case} {n}" in d["ns"]]
  ratios = {n: statistics.median(v["budget"]) / statistics.median(v["plain"]) for n, v in d["limit_ms"].items()}
  by = sorted(ratios, key=ratios.get)
  at = [r for r in sorted(ratios.values())]
  limit = [f"Of {len(by)} programs, a limit that is not reached costs {100 * (statistics.median(at) - 1):.0f} % in the middle, and under 10 % on {sum(r < 1.1 for r in at)}. "
           f"From the same session and file as the tables after this one.", "", "| Program | without | with | |", "|---|---:|---:|---:|"]
  for n in reversed(by):
    v = d["limit_ms"][n]
    limit.append(f"| `{n}` | {number(statistics.median(v['plain']))} | {number(statistics.median(v['budget']))} | {100 * (ratios[n] - 1):+.0f} % |")
  file = ROOT / "docs/benchmarks.md"
  s = file.read_text()
  for mark, text in (("shards", table), ("limit", limit)):
    begin, end = f"<!-- {mark} -->", f"<!-- end {mark} -->"
    s = s.split(begin)[0] + begin + "\n" + "\n".join(text) + "\n" + end + s.split(end, 1)[1]
  file.write_text(s)


def main():
  p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
  p.add_argument("--shards", help="a Shards 1.x binary")
  p.add_argument("--shards-version", default="Shards 1.x")
  p.add_argument("--rounds", type=int, default=5)
  p.add_argument("--cpu", type=int)
  p.add_argument("--out", type=Path)
  p.add_argument("--publish", type=Path)
  a = p.parse_args()
  if a.publish:
    return publish(a.publish)
  if not a.shards or not a.out:
    p.error("--shards and --out, or --publish")
  a.out.write_text(json.dumps(measure(a), indent=1) + "\n")


main()
