-- Recursion that builds text.
local function tree(n) if n < 1 then return "." end local h = tree(n-1) return h .. tostring(n) .. h end
local function walk(n) if n < 1 then return 1 end local w = #tostring(n) return walk(n-1) + walk(n-1) + w end
local function run()
  local start = os.clock()
  local result = #tree(12) + walk(15)
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
