# Recursion on floats.
import time

def fib(n): return n if n <= 1.0 else fib(n - 1.0) + fib(n - 2.0)
def run():
  start = time.perf_counter()
  sum = int(fib(25.0))
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
