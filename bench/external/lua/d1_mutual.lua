-- Two functions that call each other, 200 deep.
local is_odd
local function is_even(n) if n == 0 then return true end return (is_odd(n - 1)) end
is_odd = function(n) if n == 0 then return false end return (is_even(n - 1)) end
local function run()
  local start = os.clock()
  local sum = 0
  for i = 1, 20000 do if is_even(200) then sum = sum + 1 end end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
