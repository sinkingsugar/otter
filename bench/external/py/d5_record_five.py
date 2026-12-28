# A record of five fields, three set each round.
import time
def run():
  start = time.perf_counter()
  s = {"a": 0, "b": 0.5, "c": "k", "d": 0, "e": True}
  sum = 0
  for x in range(20000):
    s["a"] = x
    s["b"] = float(x)
    s["d"] = s["a"]
    sum += s["d"]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
