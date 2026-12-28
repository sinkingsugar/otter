# A table of 64 keys, each key made as text and looked up.
import time
def run():
  start = time.perf_counter()
  sum = 0
  t = {"k" + str(k): k * 7 for k in range(64)}
  for x in range(85000):
    key = "k" + str(x * 13 % 64)
    sum += t[key]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
