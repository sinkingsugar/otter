-- A balance that is charged or filled up.
local function cost(x) return x % 23 + 2 end
local function refill(b) return b + 125 end
local function run()
  local start = os.clock()
  local sum = 0
  local s = {balance = 100, count = 0}
  for x = 0, 36499 do
    local c = cost(x)
    local balance
    if s.balance > c then balance = s.balance - c else balance = refill(s.balance) end
    s = {balance = balance, count = s.count + 1}
    sum = sum + s.balance
  end
  sum = sum + s.count
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
