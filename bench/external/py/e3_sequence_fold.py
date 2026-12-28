# A sequence passed down a recursion and read by index.
import time

def fold(i, xs):
  v = xs[i]
  return v if i <= 0 else fold(i - 1, xs) + v
def run():
  start = time.perf_counter()
  sum = 0
  xs = [2, 7, 11, 8, 4, 19, 6, 1, 5, 13, 3, 12, 9, 10, 17, 21]
  for i in range(6500): sum += fold(15, xs)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
