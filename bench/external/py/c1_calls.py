import time
def step(n, by):
  if n > 1000000: return n - 1000000
  return n + by
def run():
  start = time.perf_counter()
  s = 0
  for i in range(1000000): s = step(s, 7)
  result = s
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
