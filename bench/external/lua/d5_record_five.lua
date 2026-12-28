-- A record of five fields, three set each round.
local function run()
  local start = os.clock()
  local s = {a = 0, b = 0.5, c = "k", d = 0, e = true}
  local sum = 0
  for x = 0, 19999 do
    s.a = x
    s.b = x + 0.0
    s.d = s.a
    sum = sum + s.d
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
