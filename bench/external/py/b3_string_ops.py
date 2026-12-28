import time

def run():
  start = time.perf_counter()
  s = ""
  for i in range(1000): s += f"line_{i},"
  parts = []
  for p in s.split(","):
    if p: parts.append(p.upper().replace("LINE", "ITEM"))
  result = len(parts)
  elapsed = time.perf_counter() - start
  print(f"Result: {result}")
  print(f"Time: {elapsed:.9f}s")
run()
run()
