-- Ten thousand keys made, added and looked up.
local function run()
  local start = os.clock()
  local data = {}
  for x = 0, 9999 do data["key_" .. x] = x * 2 end
  local sum = 0
  for x = 0, 9999 do sum = sum + data["key_" .. x] end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
