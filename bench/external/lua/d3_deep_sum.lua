-- A recursion 250 deep that adds on its way back.
local function deep(n) if n <= 0 then return 0 end return deep(n - 1) + n end
local function run()
  local start = os.clock()
  local sum = 0
  for i = 1, 10000 do sum = sum + deep(250) end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
