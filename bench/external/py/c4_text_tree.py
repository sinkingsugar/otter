import time
def tree(n):
  if n < 1: return "."
  h = tree(n-1)
  return h + str(n) + h
def walk(n):
  if n < 1: return 1
  w = len(str(n))
  return walk(n-1) + walk(n-1) + w
def run():
  start = time.perf_counter()
  result = len(tree(12)) + walk(15)
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
