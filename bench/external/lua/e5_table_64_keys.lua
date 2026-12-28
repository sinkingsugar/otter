-- A table of 64 keys, each key made as text and looked up.
local function run()
  local start = os.clock()
  local sum = 0
  local t = {k0 = 0, k1 = 7, k2 = 14, k3 = 21, k4 = 28, k5 = 35, k6 = 42, k7 = 49, k8 = 56, k9 = 63, k10 = 70, k11 = 77, k12 = 84, k13 = 91, k14 = 98, k15 = 105, k16 = 112, k17 = 119, k18 = 126, k19 = 133, k20 = 140, k21 = 147, k22 = 154, k23 = 161, k24 = 168, k25 = 175, k26 = 182, k27 = 189, k28 = 196, k29 = 203, k30 = 210, k31 = 217, k32 = 224, k33 = 231, k34 = 238, k35 = 245, k36 = 252, k37 = 259, k38 = 266, k39 = 273, k40 = 280, k41 = 287, k42 = 294, k43 = 301, k44 = 308, k45 = 315, k46 = 322, k47 = 329, k48 = 336, k49 = 343, k50 = 350, k51 = 357, k52 = 364, k53 = 371, k54 = 378, k55 = 385, k56 = 392, k57 = 399, k58 = 406, k59 = 413, k60 = 420, k61 = 427, k62 = 434, k63 = 441}
  for x = 0, 84999 do
    local key = "k" .. (x * 13 % 64)
    sum = sum + t[key]
  end
  local elapsed = os.clock() - start
  print("Result: " .. string.format("%.0f", sum))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
