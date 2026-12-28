-- Words put in lower case and counted in a table.
local function run()
  local start = os.clock()
  local sum = 0
  local words = {}
  for word in ("North wind north Gate BLUE wind east blue west Gate west west east north ECHO blue"):gmatch("%S+") do words[#words + 1] = word end
  local counts = {}
  for i = 1, 4300 do
    for _, word in ipairs(words) do
      local key = word:lower()
      counts[key] = (counts[key] or 0) + 1
    end
  end
  for key, n in pairs(counts) do sum = sum + n * #key end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
