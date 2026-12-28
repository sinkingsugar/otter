-- Map, Filter and Reduce over twelve numbers.
local function run()
  local start = os.clock()
  local sum = 0
  local xs = {3, 1, 5, 2, 7, 11, 9, 4, 8, 6, 13, 14}
  for x = 0, 4499 do
    local offset = x % 9
    local ys, zs = {}, {}
    for i, v in ipairs(xs) do ys[i] = v + offset end
    for _, v in ipairs(ys) do if v > 9 then zs[#zs + 1] = v end end
    local a = 0
    for _, v in ipairs(zs) do a = a + v end
    sum = sum + a
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
