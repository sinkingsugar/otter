-- A million small calls with a branch.
local function step(n, by) if n > 1000000 then return n - 1000000 else return n + by end end
local function run()
  local start = os.clock()
  local s = 0
  for i = 1, 1000000 do s = step(s, 7) end
  local result = s
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
