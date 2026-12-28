# A line written, split and its numbers read.
import time
def run():
  start = time.perf_counter()
  sum = 0
  for x in range(18500):
    y = x + 17
    fields = f"p:{x}:{y}".split(":")
    sum += int(fields[1]) + int(fields[2])
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
