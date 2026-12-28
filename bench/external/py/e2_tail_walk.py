# A call in the last place, 192 deep, that carries its sum.
import time

def walk(n, acc): return acc if n <= 0 else walk(n - 1, n + acc)
def run():
  start = time.perf_counter()
  sum = 0
  for x in range(750): sum += walk(192, x)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
