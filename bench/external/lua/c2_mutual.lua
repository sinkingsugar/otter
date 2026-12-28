-- Mutual recursion.
local even, odd
function even(n) if n == 0 then return true end local r = odd(n-1) return r end
function odd(n) if n == 0 then return false end local r = even(n-1) return r end
local function run()
  local start = os.clock()
  local c = 0
  for i = 1, 5000 do if even(200) then c = c + 1 end end
  local result = c
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
