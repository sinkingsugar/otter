-- A record within a record, made anew each round.
local function run()
  local start = os.clock()
  local sum = 0
  local s = {id = 0, meta = {tag = "a", valid = true, weight = 0.0}}
  for x = 0, 23999 do
    local w = x * 0.5
    s = {id = x, meta = {tag = s.meta.tag, valid = s.meta.valid, weight = w}}
    sum = sum + math.floor(s.meta.weight) + s.id
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
