# A list of records walked, two fields read of each.
import time
def run():
  start = time.perf_counter()
  sum = 0
  items = [{"units": x % 27, "price": x % 11 + 2} for x in range(231)]
  for i in range(320):
    for item in items:
      if item["units"] > 12: sum += item["units"] * item["price"]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
