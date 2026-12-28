# A function of four parameters.
import time

def blend(x, a, b, c, d): return (x * a + b + c) % d
def run():
  start = time.perf_counter()
  sum = 0
  for x in range(120000): sum += blend(x, 3, x, 7, 31)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
