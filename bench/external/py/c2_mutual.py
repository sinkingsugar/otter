import time
def even(n):
  if n == 0: return True
  return odd(n-1)
def odd(n):
  if n == 0: return False
  return even(n-1)
def run():
  start = time.perf_counter()
  c = 0
  for i in range(5000):
    if even(200): c += 1
  result = c
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
