-- A million rounds of arithmetic.
local function run()
  local start = os.clock()
  local t = 0
  for x = 0, 999999 do t = t + (((x + 1 + 2 + 3) * 2 - 1) + 5) end
  local result = t
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
