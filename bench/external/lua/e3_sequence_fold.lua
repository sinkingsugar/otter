-- A sequence passed down a recursion and read by index.
local function fold(i, xs) local v = xs[i + 1] if i <= 0 then return v end return fold(i - 1, xs) + v end
local function run()
  local start = os.clock()
  local sum = 0
  local xs = {2, 7, 11, 8, 4, 19, 6, 1, 5, 13, 3, 12, 9, 10, 17, 21}
  for i = 1, 6500 do sum = sum + fold(15, xs) end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
