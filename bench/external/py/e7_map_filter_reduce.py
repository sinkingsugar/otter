# Map, Filter and Reduce over twelve numbers.
import time
def run():
  start = time.perf_counter()
  total = 0
  xs = [3, 1, 5, 2, 7, 11, 9, 4, 8, 6, 13, 14]
  for x in range(4500):
    offset = x % 9
    ys = [v + offset for v in xs]
    zs = [v for v in ys if v > 9]
    a = 0
    for v in zs: a += v
    total += a
  sum = total
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
