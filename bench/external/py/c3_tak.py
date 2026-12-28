import time
def tak(x,y,z):
  if x <= y: return z
  return tak(tak(x-1,y,z), tak(y-1,z,x), tak(z-1,x,y))
def run():
  start = time.perf_counter()
  result = tak(18,12,6)
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
