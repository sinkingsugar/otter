-- A million calls of a function that adds.
local function step(x) return x + 3 end
local function run()
  local start = os.clock()
  local sum = 0
  for i = 1, 1000000 do sum = step(sum) end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
