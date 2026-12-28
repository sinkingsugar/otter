import time

def run():
  start = time.perf_counter()
  s = {"a": 0, "b": 0, "c": 0}
  for x in range(10000):
    s["a"] = x
    assert s["a"] == x
    s["b"] = x
    assert s["b"] == x
    s["c"] = x
    assert s["c"] == x
  result = s["c"]
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
