-- A table of 37 long keys made, filtered and looked up.
local function run()
  local start = os.clock()
  local sum = 0
  for i = 1, 600 do
    local t = {}
    for x = 0, 36 do t["group/tenant/" .. (100036 - x)] = x + 3 end
    local remaining, count = {}, 0
    for key, v in pairs(t) do if v % 3 > 0 then remaining[key] = v count = count + 1 end end
    sum = sum + count
    for x = 0, 36 do sum = sum + (remaining["group/tenant/" .. (x + 100000)] or 0) * x end
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
