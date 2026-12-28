import time
def sum_(t,a,b):
  n = b - a
  if n <= 1: return t[a]
  m = n // 2 + a
  return sum_(t,a,m) + sum_(t,m,b)
def run():
  start = time.perf_counter()
  t = [0]
  for i in range(1, 32768): t.append(i)
  result = sum_(t,0,32768)
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
