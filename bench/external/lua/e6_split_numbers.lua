-- A line written, split and its numbers read.
local function run()
  local start = os.clock()
  local sum = 0
  for x = 0, 18499 do
    local y = x + 17
    local fields = {}
    for field in ("p:" .. x .. ":" .. y):gmatch("[^:]+") do fields[#fields + 1] = field end
    sum = sum + tonumber(fields[2]) + tonumber(fields[3])
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
