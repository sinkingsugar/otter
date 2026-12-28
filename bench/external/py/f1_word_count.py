# Words put in lower case and counted in a table.
import time
def run():
  start = time.perf_counter()
  sum = 0
  words = "North wind north Gate BLUE wind east blue west Gate west west east north ECHO blue".split(" ")
  counts = {}
  for i in range(4300):
    for word in words:
      key = word.lower()
      counts[key] = counts.get(key, 0) + 1
  for key, n in counts.items(): sum += n * len(key)
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
