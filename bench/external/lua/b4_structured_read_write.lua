-- Record fields set, with conversions.
-- Lua 5.1's family has one kind of number, and no such function.
local tointeger = math.tointeger or function(x) return x end
local function run()
  local start = os.clock()
  local s = {a = 0, b = 0.0, c = ""}
  for x = 0, 9999 do
    s.a = x assert(s.a == x)
    s.b = x + 0.0 assert(math.floor(s.b) == x)
    s.c = tostring(x) assert(tointeger(tonumber(s.c)) == x)
  end
  local result = s.a
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
