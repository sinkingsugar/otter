-- Recursive Fibonacci of 30.
local function fib(n) if n <= 1 then return n end return fib(n-1) + fib(n-2) end
local function run()
  local start = os.clock()
  local result = fib(30)
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
