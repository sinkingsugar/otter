-- A record kept as it was while its fields are set.
local function run()
  local start = os.clock()
  local sum = 0
  local r = {level = 0, tag = "idle"}
  for x = 0, 58999 do
    local before = {level = r.level, tag = r.tag}
    r.level = x % 19
    r.tag = r.level > 8 and "busy" or "idle"
    sum = sum + (before.tag == r.tag and before.level or 100)
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
