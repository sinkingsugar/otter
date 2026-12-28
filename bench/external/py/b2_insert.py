# Ten thousand keys made, added and looked up.
import time
def run():
  start = time.perf_counter()
  data = {}
  for x in range(10000): data["key_" + str(x)] = x * 2
  sum = 0
  for x in range(10000): sum += data["key_" + str(x)]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
