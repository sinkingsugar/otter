-- A list of records walked, two fields read of each.
local function run()
  local start = os.clock()
  local sum = 0
  local items = {}
  for x = 0, 230 do items[#items + 1] = {units = x % 27, price = x % 11 + 2} end
  for i = 1, 320 do
    for _, item in ipairs(items) do
      if item.units > 12 then sum = sum + item.units * item.price end
    end
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
