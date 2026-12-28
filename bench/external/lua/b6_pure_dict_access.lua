-- Record fields set and read.
local function run()
  local start = os.clock()
  local s = {a = 0, b = 0, c = 0}
  for x = 0, 9999 do
    s.a = x assert(s.a == x)
    s.b = x assert(s.b == x)
    s.c = x assert(s.c == x)
  end
  local result = s.c
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
