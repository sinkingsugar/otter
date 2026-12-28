-- A call in the last place, 192 deep, that carries its sum.
local function walk(n, acc) if n <= 0 then return acc end return walk(n - 1, n + acc) end
local function run()
  local start = os.clock()
  local sum = 0
  for x = 0, 749 do sum = sum + walk(192, x) end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
