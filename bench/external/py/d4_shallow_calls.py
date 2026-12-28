# A million calls of a function that adds.
import time

def step(x): return x + 3
def run():
  start = time.perf_counter()
  sum = 0
  for i in range(1000000): sum = step(sum)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
