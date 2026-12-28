-- Numbers to text and back.
-- Lua 5.1's family has one kind of number, and no such function.
local tointeger = math.tointeger or function(x) return x end
local function run()
  local start = os.clock()
  local last
  for x = 0, 9999 do
    local b = x + 0.0 assert(math.floor(b) == x)
    local c = tostring(x) assert(tointeger(tonumber(c)) == x) last = x
  end
  local result = last
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
