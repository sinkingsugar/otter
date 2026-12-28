# A balance that is charged or filled up.
import time

def cost(x): return x % 23 + 2
def refill(b): return b + 125
def run():
  start = time.perf_counter()
  sum = 0
  s = {"balance": 100, "count": 0}
  for x in range(36500):
    c = cost(x)
    balance = s["balance"] - c if s["balance"] > c else refill(s["balance"])
    s = {"balance": balance, "count": s["count"] + 1}
    sum += s["balance"]
  sum += s["count"]
  elapsed = time.perf_counter() - start
  print(f"Result: {sum}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
