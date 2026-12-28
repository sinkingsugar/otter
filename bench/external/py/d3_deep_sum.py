# A recursion 250 deep that adds on its way back.
import time

def deep(n): return 0 if n <= 0 else deep(n - 1) + n
def run():
  start = time.perf_counter()
  sum = 0
  for i in range(10000): sum += deep(250)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
