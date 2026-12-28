import time
def fib(n):
  if n <= 1: return n
  return fib(n-1) + fib(n-2)
def run():
  start = time.perf_counter()
  result = fib(30)
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
