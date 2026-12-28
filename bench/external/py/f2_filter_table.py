# A table of 37 long keys made, filtered and looked up.
import time
def run():
  start = time.perf_counter()
  sum = 0
  for i in range(600):
    t = {}
    for x in range(37): t["group/tenant/" + str(100036 - x)] = x + 3
    remaining = {key: v for key, v in t.items() if v % 3 > 0}
    sum += len(remaining)
    for x in range(37): sum += remaining.get("group/tenant/" + str(x + 100000), 0) * x
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
