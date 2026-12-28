-- 10,000 keys added, looked up, walked.
local function run()
  local start = os.clock()
  local d = {}
  for i = 0, 9999 do d["key_" .. i] = i * 2 end
  local t = 0
  for i = 0, 9999 do t = t + d["key_" .. i] end
  local c = 0
  for k, v in pairs(d) do c = c + 1 end
  local result = t + c
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
