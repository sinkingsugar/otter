-- A function of four parameters.
local function blend(x, a, b, c, d) return (x * a + b + c) % d end
local function run()
  local start = os.clock()
  local sum = 0
  for x = 0, 119999 do sum = sum + blend(x, 3, x, 7, 31) end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
