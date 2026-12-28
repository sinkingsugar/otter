import time

def run():
  start = time.perf_counter()
  t = 0
  for x in range(1000000): t = t + (((x + 1 + 2 + 3) * 2 - 1) + 5)
  result = t
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
