import time

def run():
  start = time.perf_counter()
  for x in range(10000):
    b = float(x)
    assert int(b) == x
    c = str(x)
    assert int(c) == x
  result = x
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
