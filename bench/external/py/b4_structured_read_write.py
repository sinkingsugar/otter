import time

def run():
  start = time.perf_counter()
  s = {"a": 0, "b": 0.0, "c": ""}
  for x in range(10000):
    s["a"] = x
    assert s["a"] == x
    s["b"] = float(x)
    assert int(s["b"]) == x
    s["c"] = str(x)
    assert int(s["c"]) == x
  result = s["a"]
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
