-- Takeuchi's function.
local function tak(x,y,z) if x <= y then return z end local a,b,c = tak(x-1,y,z), tak(y-1,z,x), tak(z-1,x,y) local r = tak(a,b,c) return r end
local function run()
  local start = os.clock()
  local result = tak(18,12,6)
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
