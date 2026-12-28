# Two functions that call each other, 200 deep.
import time

def is_even(n): return True if n == 0 else is_odd(n - 1)
def is_odd(n): return False if n == 0 else is_even(n - 1)
def run():
  start = time.perf_counter()
  sum = 0
  for i in range(20000):
    if is_even(200): sum += 1
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
