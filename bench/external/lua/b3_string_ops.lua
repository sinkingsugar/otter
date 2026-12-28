-- Text built, split, changed.
local function split(text, separator)
  local parts = {}
  local from = 1
  local first, last = string.find(text, separator, from)
  while first do
    table.insert(parts, string.sub(text, from, first - 1))
    from = last + 1
    first, last = string.find(text, separator, from)
  end
  table.insert(parts, string.sub(text, from))
  return parts
end
local function run()
  local start = os.clock()
  local text = ""
  for i = 0, 999 do text = text .. "line_" .. i .. "," end
  local made = {}
  for _, part in ipairs(split(text, ",")) do
    if part ~= "" then
      local replaced = string.gsub(string.upper(part), "LINE", "ITEM")
      table.insert(made, replaced)
    end
  end
  local result = #made
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
