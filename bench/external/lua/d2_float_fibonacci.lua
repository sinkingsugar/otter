-- Recursion on floats.
local function fib(n) if n <= 1.0 then return n end return fib(n - 1.0) + fib(n - 2.0) end
local function run()
  local start = os.clock()
  local sum = math.floor(fib(25.0))
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
