# A record kept as it was while its fields are set.
import time
def run():
  start = time.perf_counter()
  sum = 0
  r = {"level": 0, "tag": "idle"}
  for x in range(59000):
    before = dict(r)
    r["level"] = x % 19
    r["tag"] = "busy" if r["level"] > 8 else "idle"
    sum += before["level"] if before["tag"] == r["tag"] else 100
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
