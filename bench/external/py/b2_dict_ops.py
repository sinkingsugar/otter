import time

def run():
  start = time.perf_counter()
  d = {}
  for i in range(10000): d[f"key_{i}"] = i * 2
  t = 0
  for i in range(10000): t += d[f"key_{i}"]
  c = 0
  for k, v in d.items(): c += 1
  result = t + c
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
