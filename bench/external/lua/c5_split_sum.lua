-- A sequence summed by halves.
local function sum(t,a,b) local n = b - a if n <= 1 then return t[a+1] end local m = n // 2 + a return sum(t,a,m) + sum(t,m,b) end
local function run()
  local start = os.clock()
  local t = {0}
  for i = 1, 32767 do t[#t+1] = i end
  local result = sum(t,0,32768)
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
