# A record within a record, made anew each round.
import time
def run():
  start = time.perf_counter()
  sum = 0
  s = {"id": 0, "meta": {"tag": "a", "valid": True, "weight": 0.0}}
  for x in range(24000):
    w = x * 0.5
    s = {"id": x, "meta": {"tag": s["meta"]["tag"], "valid": s["meta"]["valid"], "weight": w}}
    sum += int(s["meta"]["weight"]) + s["id"]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
