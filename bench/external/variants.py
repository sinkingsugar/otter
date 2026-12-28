#!/usr/bin/env python3
"""Programs of other sizes, types and shapes than the ones in `otr/`, so that
what is made fast there is not fast only there. Each is written once for Otter
and once for Lua, and must give the same result.

  variants.py DIRECTORY                 writes them, NAME.otr and NAME.lua
  variants.py --run [--cpu N] [--trials N] [--only REGEX] [--lua LUA] \\
              [--json FILE] LABEL=OTTER...
      times them, one trial of every column after the other, and prints the
      medians of the warm runs in ms
"""
import argparse, json, re, statistics, subprocess, sys, tempfile
from pathlib import Path

# name: (functions, body ending in a binding of `result`), for Otter and Lua.
P = {}


def add(name, otter, lua, functions="", lua_functions=""):
  P[name] = (functions, otter, lua_functions, lua)


# Conversions.
add("conv_negative", """
  -5000000 | Var(x)  0 | Var(sum)
  Repeat({
    x | ToString = t  t | ToInt | Math.Add(sum) | Update(sum)
    x | Math.Add(1013) | Update(x)
  } times: 10000)
  sum = result""", """
  local x, sum = -5000000, 0
  for i = 1, 10000 do local t = tostring(x) sum = sum + math.tointeger(tonumber(t)) x = x + 1013 end
  local result = sum""")
add("conv_wide", """
  1234567890123 | Var(x)  0 | Var(sum)
  Repeat({
    x | ToString | ToInt | Math.Mod(1000) | Math.Add(sum) | Update(sum)
    x | Math.Add(99991) | Update(x)
  } times: 10000)
  sum = result""", """
  local x, sum = 1234567890123, 0
  for i = 1, 10000 do sum = sum + math.tointeger(tonumber(tostring(x))) % 1000 x = x + 99991 end
  local result = sum""")
add("conv_fractions", """
  0 | Var(x)  0 | Var(sum)
  Repeat({
    x | ToFloat | Math.Multiply(0.25) = f
    f | ToString | ToFloat | ToInt | Math.Add(sum) | Update(sum)
    Math.Inc(x)
  } times: 10000)
  sum = result""", """
  local sum = 0
  for x = 0, 9999 do local f = x * 0.25 sum = sum + math.floor(tonumber(tostring(f))) end
  local result = sum""")
add("conv_expect", """
  [1 2.5 "x" true] | ToAny = items
  0 | Var(sum)
  Repeat({
    items | Take(0) | ExpectInt | Math.Add(sum) | Update(sum)
    items | Take(2) | ExpectString | Count | Math.Add(sum) | Update(sum)
  } times: 10000)
  sum = result""", """
  local items = {1, 2.5, "x", true}
  local sum = 0
  for i = 1, 10000 do sum = sum + items[1] sum = sum + #items[3] end
  local result = sum""")
add("conv_called", """
  0 | Var(x)  0 | Var(sum)
  Repeat({ x | Again | Math.Add(sum) | Update(sum)  Math.Inc(x) } times: 10000)
  sum = result""", """
  local sum = 0
  for x = 0, 9999 do sum = sum + again(x) end
  local result = sum""", """
@fn(Again input: Int output: Int params: {} { ToString | ToInt })
""", """
local function again(x) return math.tointeger(tonumber(tostring(x))) end
""")
# Records.
add("rec_two", """
  {n: 0 t: 0} | Var(s)
  Repeat({
    {n: (s.n | Math.Add(1)) t: s.t} | Update(s)
    {n: s.n t: (s.t | Math.Add(s.n))} | Update(s)
  } times: 20000)
  s.t = result""", """
  local s = {n = 0, t = 0}
  for i = 1, 20000 do s.n = s.n + 1 s.t = s.t + s.n end
  local result = s.t""")
add("rec_eight", """
  {a: 0 b: 0 c: 0 d: 0 e: 0.5 f: "f" g: true h: 0} | Var(s)  0 | Var(x)
  Repeat({
    x | Update(s "a")  s.a | Update(s "d")  s.d | Math.Add(s.h) | Update(s "h")
    x | ToFloat | Update(s "e")
    Math.Inc(x)
  } times: 20000)
  s.h = result""", """
  local s = {a = 0, b = 0, c = 0, d = 0, e = 0.5, f = "f", g = true, h = 0}
  for x = 0, 19999 do s.a = x s.d = s.a s.h = s.d + s.h s.e = x + 0.0 end
  local result = s.h""")
add("rec_nested", """
  {pos: {x: 1 y: 2} name: "n"} | Var(s)  0 | Var(sum)
  Repeat({
    {pos: {x: (s.pos.x | Math.Add(1)) y: s.pos.y} name: s.name} | Update(s)
    s.pos.x | Math.Add(s.pos.y) | Math.Add(sum) | Update(sum)
  } times: 10000)
  sum = result""", """
  local s = {pos = {x = 1, y = 2}, name = "n"}
  local sum = 0
  for i = 1, 10000 do s.pos = {x = s.pos.x + 1, y = s.pos.y} sum = sum + s.pos.x + s.pos.y end
  local result = sum""")
add("rec_texts", """
  {first: "a" last: "b" full: ""} | Var(s)  0 | Var(n)
  Repeat({
    [s.first " " s.last] | String.Format | Update(s "full")
    s.full | Count | Math.Add(n) | Update(n)
  } times: 10000)
  n = result""", """
  local s = {first = "a", last = "b", full = ""}
  local n = 0
  for i = 1, 10000 do s.full = s.first .. " " .. s.last n = n + #s.full end
  local result = n""")
add("rec_passed", """
  {a: 0 b: 0.0} | Var(s)
  Repeat({ s | Step | Update(s) } times: 10000)
  s.a = result""", """
  local s = {a = 0, b = 0.0}
  for i = 1, 10000 do s = step(s) end
  local result = s.a""", """
@fn(Step input: {a: Int b: Float} output: {a: Int b: Float} params: {} {
  = s
  {a: (s.a | Math.Add(1)) b: (s.b | Math.Add(0.5))}
})
""", """
local function step(s) return {a = s.a + 1, b = s.b + 0.5} end
""")
add("rec_rows", """
  [{id: 0 v: 1.5}] | Var(rows)  1 | Var(i)
  Repeat({ {id: i v: 1.5} | Push(rows)  Math.Inc(i) } times: 4999)
  0 | Var(sum)
  rows | ForEach(r { r.id | Math.Add(sum) | Update(sum) })
  sum = result""", """
  local rows = {}
  for i = 0, 4999 do rows[#rows + 1] = {id = i, v = 1.5} end
  local sum = 0
  for _, r in ipairs(rows) do sum = sum + r.id end
  local result = sum""")
add("rec_path", """
  {a: {b: {c: 1 d: "x"} e: 2}} | Var(s)  0 | Var(sum)
  Repeat({ s.a.b.c | Math.Add(sum) | Update(sum)  s.a.e | Math.Add(sum) | Update(sum) } times: 50000)
  sum = result""", """
  local s = {a = {b = {c = 1, d = "x"}, e = 2}}
  local sum = 0
  for i = 1, 50000 do sum = sum + s.a.b.c sum = sum + s.a.e end
  local result = sum""")
add("rec_read_wide", """
  {a: 1 b: 2 c: 3 d: 4.5 e: "e" f: 6 g: 7 h: true} = s  0 | Var(sum)
  Repeat({ s.a | Math.Add(s.b) | Math.Add(s.c) | Math.Add(s.f) | Math.Add(s.g) | Math.Add(sum) | Update(sum) } times: 30000)
  sum = result""", """
  local s = {a = 1, b = 2, c = 3, d = 4.5, e = "e", f = 6, g = 7, h = true}
  local sum = 0
  for i = 1, 30000 do sum = sum + s.a + s.b + s.c + s.f + s.g end
  local result = sum""")
add("seq_index", """
  [5 6 7 8] | Var(xs)  0 | Var(sum)  0 | Var(i)
  Repeat({ i | Math.Mod(4) = k  xs | Take(k) | Math.Add(sum) | Update(sum)  xs.2 | Math.Add(sum) | Update(sum)  Math.Inc(i) } times: 50000)
  sum = result""", """
  local xs = {5, 6, 7, 8}
  local sum = 0
  for i = 0, 49999 do sum = sum + xs[i % 4 + 1] sum = sum + xs[3] end
  local result = sum""")
add("seq_push_shared", """
  [1 2 3] = base  0 | Var(n)
  Repeat({ base | Var(own)  4 | Push(own)  own | Count | Math.Add(n) | Update(n) } times: 10000)
  n = result""", """
  local base, n = {1, 2, 3}, 0
  for i = 1, 10000 do local own = {table.unpack(base)} own[#own + 1] = 4 n = n + #own end
  local result = n""")
# Text.
add("text_lower_longer", """
  0 | Var(n)  0 | Var(x)
  Repeat({
    ["Item Number " x " Of Many"] | String.Format | String.ToLower | String.Replace("item" "the thing") | Count | Math.Add(n) | Update(n)
    Math.Inc(x)
  } times: 3000)
  n = result""", """
  local n = 0
  for x = 0, 2999 do
    local s = ("Item Number " .. x .. " Of Many"):lower():gsub("item", "the thing")
    n = n + #s
  end
  local result = n""")
add("text_split_long", """
  "" | Var(s)  0 | Var(x)
  Repeat({ ["w" x "; "] | String.Format | AppendTo(s)  Math.Inc(x) } times: 3000)
  0 | Var(n)
  s | String.Split("; ") | ForEach(p { p | Count | Math.Add(n) | Update(n) })
  n = result""", """
  local parts = {}
  local s = ""
  for x = 0, 2999 do s = s .. "w" .. x .. "; " end
  local n = 0
  for p in s:gmatch("[^;]+") do n = n + #p end
  local result = n - 3000""")
add("text_join", """
  0 | Var(n)  0 | Var(x)
  Repeat({
    x | ToString = a
    [a "left" "right" a] | String.Join("/") | Count | Math.Add(n) | Update(n)
    Math.Inc(x)
  } times: 5000)
  n = result""", """
  local n = 0
  for x = 0, 4999 do local a = tostring(x) n = n + #table.concat({a, "left", "right", a}, "/") end
  local result = n""")
add("text_grow_line", """
  "" | Var(s)  0 | Var(x)
  Repeat({ "a line of text\\n" | AppendTo(s)  Math.Inc(x) } times: 4000)
  s | Count = result""", """
  local s = ""
  for x = 1, 4000 do s = s .. "a line of text\\n" end
  local result = #s""")
add("text_grow_read", """
  "" | Var(s)  0 | Var(n)
  Repeat({ "ab" | AppendTo(s)  s | Count | Math.Add(n) | Update(n) } times: 2000)
  n = result""", """
  local s, n = "", 0
  for x = 1, 2000 do s = s .. "ab" n = n + #s end
  local result = n""")
add("text_compare", """
  0 | Var(n)
  ["red" "green" "blue" "a somewhat longer text"] = names
  Repeat({
    names | ForEach(name { name | Is("blue") | When({} {Math.Inc(n)})  name | IsNot("a somewhat longer text") | When({} {Math.Inc(n)}) })
  } times: 2500)
  n = result""", """
  local n = 0
  local names = {"red", "green", "blue", "a somewhat longer text"}
  for i = 1, 2500 do for _, name in ipairs(names) do
    if name == "blue" then n = n + 1 end
    if name ~= "a somewhat longer text" then n = n + 1 end
  end end
  local result = n""")
WORDS = " ".join("the cat sat on the mat and the dog ran to the red door".split() * 4)
add("text_count_words", f"""
  "{WORDS}" | String.Split(" ") = words
  {{}} | Var(counts)
  Repeat({{
    words | ForEach(w {{
      counts | Take(w) | If({{IsNone}} {{0}} {{ExpectInt}}) | Math.Add(1) | Update(counts w)
    }})
  }} times: 200)
  counts | Take("the") | ExpectInt = result""", f"""
  local words = {{}}
  for w in ("{WORDS}"):gmatch("%S+") do words[#words + 1] = w end
  local counts = {{}}
  for i = 1, 200 do for _, w in ipairs(words) do counts[w] = (counts[w] or 0) + 1 end end
  local result = counts["the"]""")
add("text_count_many", """
  {} | Var(counts)  0 | Var(x)
  Repeat({
    ["w" (x | Math.Multiply(7919) | Math.Mod(500))] | String.Format = w
    counts | Take(w) | If({IsNone} {0} {ExpectInt}) | Math.Add(1) | Update(counts w)
    Math.Inc(x)
  } times: 20000)
  counts | Take("w499") | ExpectInt = result""", """
  local counts = {}
  for x = 0, 19999 do local w = "w" .. (x * 7919 % 500) counts[w] = (counts[w] or 0) + 1 end
  local result = counts["w499"]""")
add("match_texts", """
  [{kind: "add" n: 3} {kind: "sub" n: 1} {kind: "mul" n: 2} {kind: "nothing" n: 9}] = ops
  1 | Var(v)
  Repeat({ ops | ForEach(o { v | Apply(kind: o.kind n: o.n) | Math.Mod(100003) | Update(v) }) } times: 5000)
  v = result""", """
  local ops = {{kind="add", n=3}, {kind="sub", n=1}, {kind="mul", n=2}, {kind="nothing", n=9}}
  local v = 1
  for i = 1, 5000 do for _, o in ipairs(ops) do v = apply(v, o.kind, o.n) % 100003 end end
  local result = v""", """
@fn(Apply input: Int output: Int params: {kind: String n: Int} {
  = v
  kind | Match(["add" {v | Math.Add(n)} "sub" {v | Math.Subtract(n)} "mul" {v | Math.Multiply(n)}] default: {v})
})
""", """
local function apply(v, kind, n)
  if kind == "add" then return v + n elseif kind == "sub" then return v - n
  elseif kind == "mul" then return v * n else return v end
end
""")
STATES = [f"state_{c}" for c in "abcdefghijkl"]
add("match_twelve", "\n  [" + " ".join(f'"{s}"' for s in STATES) + """] = names
  0 | Var(sum)
  Repeat({ names | ForEach(s { s | Code | Math.Add(sum) | Update(sum) }) } times: 1500)
  sum = result""", "\n  local names = {" + ", ".join(f'"{s}"' for s in STATES) + """}
  local sum = 0
  for i = 1, 1500 do for _, s in ipairs(names) do sum = sum + code(s) end end
  local result = sum""", "\n@fn(Code input: String output: Int params: {} {\n  Match([" + " ".join(
      f'"{s}" {{{i}}}' for i, s in enumerate(STATES)) + "] default: {-1})\n})\n",
    "\nlocal function code(s)\n  " + " else".join(
      f'if s == "{s}" then return {i}' for i, s in enumerate(STATES)) + " else return -1 end\nend\n")
add("match_ints", """
  0 | Var(x)  0 | Var(sum)
  Repeat({
    x | Math.Mod(5) | Match([0 {1} 1 {10} 2 {100} 3 {1000}] default: {0}) | Math.Add(sum) | Update(sum)
    Math.Inc(x)
  } times: 20000)
  sum = result""", """
  local sum = 0
  for x = 0, 19999 do
    local m, r = x % 5, 0
    if m == 0 then r = 1 elseif m == 1 then r = 10 elseif m == 2 then r = 100 elseif m == 3 then r = 1000 end
    sum = sum + r
  end
  local result = sum""")
# Arithmetic.
add("math_horner", """
  0 | Var(x)  0 | Var(sum)
  Repeat({
    x | Math.Multiply(3) | Math.Add(7) | Math.Multiply(x) | Math.Add(11) | Math.Mod(1009) | Math.Add(sum) | Update(sum)
    Math.Inc(x)
  } times: 300000)
  sum = result""", """
  local sum = 0
  for x = 0, 299999 do sum = sum + ((x * 3 + 7) * x + 11) % 1009 end
  local result = sum""")
add("math_floats", """
  0.0 | Var(y)  1.0 | Var(x)
  Repeat({
    x | Math.Multiply(0.5) | Math.Add(1.25) | Math.Subtract(0.75) | Math.Multiply(x) | Math.Add(y) | Math.Multiply(0.5) | Update(y)
    x | Math.Add(0.001) | Update(x)
  } times: 300000)
  y | ToInt = result""", """
  local x, y = 1.0, 0.0
  for i = 1, 300000 do y = ((x * 0.5 + 1.25 - 0.75) * x + y) * 0.5 x = x + 0.001 end
  local result = math.floor(y)""")
add("math_collatz", """
  0 | Var(steps)  1 | Var(i)
  Repeat({
    i | Var(n)
    While({n | IsNot(1)} {
      n | Math.Mod(2) | If({Is(0)} {n | Math.Divide(2)} {n | Math.Multiply(3) | Math.Add(1)}) | Update(n)
      Math.Inc(steps)
    })
    Math.Inc(i)
  } times: 3000)
  steps = result""", """
  local steps = 0
  for i = 1, 3000 do
    local n = i
    while n ~= 1 do if n % 2 == 0 then n = n // 2 else n = n * 3 + 1 end steps = steps + 1 end
  end
  local result = steps""")
add("math_two_totals", """
  0 | Var(a)  1 | Var(b)  0 | Var(i)
  Repeat({
    a | Math.Add(b) | Math.Mod(1000003) = c
    b | Update(a)  c | Update(b)
    Math.Inc(i)
  } times: 300000)
  a = result""", """
  local a, b = 0, 1
  for i = 1, 300000 do a, b = b, (a + b) % 1000003 end
  local result = a""")
add("math_short", """
  0 | Var(sum)  0 | Var(x)
  Repeat({ x | Math.Add(1) | Math.Add(sum) | Update(sum)  Math.Inc(x) } times: 500000)
  sum = result""", """
  local sum = 0
  for x = 0, 499999 do sum = sum + x + 1 end
  local result = sum""")
add("math_max_min", """
  0 | Var(hi)  0 | Var(x)
  Repeat({
    x | Math.Multiply(7919) | Math.Mod(10007) | Math.Max(hi) | Math.Min(9000) | Update(hi)
    Math.Inc(x)
  } times: 200000)
  hi = result""", """
  local hi = 0
  for x = 0, 199999 do hi = math.min(math.max(x * 7919 % 10007, hi), 9000) end
  local result = hi""")
# Calls.
add("call_three_way", """
  0 | Var(c)
  Repeat({ 201 | A | Math.Add(c) | Update(c) } times: 3000)
  c = result""", """
  local c = 0
  for i = 1, 3000 do c = c + a(201) end
  local result = c""", """
@fn(A input: Int output: Int params: {} { = n  n | If({IsLessEqual(0)} {1} {n | Math.Subtract(1) | B}) })
@fn(B input: Int output: Int params: {} { = n  n | If({IsLessEqual(0)} {2} {n | Math.Subtract(1) | C}) })
@fn(C input: Int output: Int params: {} { = n  n | If({IsLessEqual(0)} {3} {n | Math.Subtract(1) | A}) })
""", """
local b, c_
local function a(n) if n <= 0 then return 1 end return (b(n - 1)) end
b = function(n) if n <= 0 then return 2 end return (c_(n - 1)) end
c_ = function(n) if n <= 0 then return 3 end return (a(n - 1)) end
""")
add("call_count_down", """
  0 | Var(c)
  Repeat({ 240 | Down(acc: 0) | Math.Add(c) | Update(c) } times: 3000)
  c = result""", """
  local c = 0
  for i = 1, 3000 do c = c + down(240, 0) end
  local result = c""", """
@fn(Down input: Int output: Int params: {acc: Int} {
  = n
  n | If({Is(0)} {acc} {acc | Math.Add(n) = more  n | Math.Subtract(1) | Down(acc: more)})
})
""", """
local function down(n, acc) if n == 0 then return acc end return (down(n - 1, acc + n)) end
""")
add("call_ackermann", """
  2 | Ack(n: 110) = result""", """
  local result = ack(2, 110)""", """
@fn(Ack input: Int output: Int params: {n: Int} {
  = m
  m | If({Is(0)} {n | Math.Add(1)} {
    n | If({Is(0)} {m | Math.Subtract(1) | Ack(n: 1)} {
      n | Math.Subtract(1) = less
      m | Ack(n: less) = inner
      m | Math.Subtract(1) | Ack(n: inner)
    })
  })
})
""", """
local function ack(m, n)
  if m == 0 then return n + 1 end
  if n == 0 then return (ack(m - 1, 1)) end
  return (ack(m - 1, ack(m, n - 1)))
end
""")
add("call_float_sum", """
  0.0 | Var(c)
  Repeat({ 200.0 | SumF | Math.Add(c) | Update(c) } times: 3000)
  c | ToInt = result""", """
  local c = 0.0
  for i = 1, 3000 do c = c + sumf(200.0) end
  local result = math.floor(c)""", """
@fn(SumF input: Float output: Float params: {} {
  = n
  n | If({IsLessEqual(0.0)} {0.0} {n | Math.Subtract(1.0) | SumF | Math.Add(n)})
})
""", """
local function sumf(n) if n <= 0.0 then return 0.0 end return sumf(n - 1.0) + n end
""")
add("call_shallow_two", """
  0 | Var(x)  0 | Var(y)
  Repeat({ x | Mix(k: y) | Update(x)  x | Halve | Update(y) } times: 200000)
  x = result""", """
  local x, y = 0, 0
  for i = 1, 200000 do x = mix(x, y) y = halve(x) end
  local result = x""", """
@fn(Mix input: Int output: Int params: {k: Int} { Math.Add(k) | Math.Add(3) | Math.Mod(65521) })
@fn(Halve input: Int output: Int params: {} { Math.Divide(2) })
""", """
local function mix(x, k) return (x + k + 3) % 65521 end
local function halve(x) return x // 2 end
""")
add("call_shallow_float", """
  0.0 | Var(x)
  Repeat({ x | Ease | Update(x) } times: 300000)
  x | Math.Multiply(1000.0) | ToInt = result""", """
  local x = 0.0
  for i = 1, 300000 do x = ease(x) end
  local result = math.floor(x * 1000.0)""", """
@fn(Ease input: Float output: Float params: {} { Math.Multiply(0.5) | Math.Add(1.0) })
""", """
local function ease(x) return x * 0.5 + 1.0 end
""")
add("call_texts", """
  0 | Var(n)
  Repeat({ "ab" | Wrap(times: 6) | Count | Math.Add(n) | Update(n) } times: 1500)
  n = result""", """
  local n = 0
  for i = 1, 1500 do n = n + #wrap("ab", 6) end
  local result = n""", """
@fn(Wrap input: String output: String params: {times: Int} {
  = s
  times | If({Is(0)} {s} {times | Math.Subtract(1) = less  ["<" s ">"] | String.Join | Wrap(times: less)})
})
""", """
local function wrap(s, times) if times == 0 then return s end return (wrap("<" .. s .. ">", times - 1)) end
""")

# Tables with keys of their own: made before the clock starts would favour
# nobody, so every program makes its keys as it goes, as `b2` does.
ORDER = {
  "up": ("x", "x"),
  "down": ("{n} | Math.Subtract(x)", "{n} - x"),
  "scattered": ("x | Math.Multiply(7919) | Math.Mod({m})", "x * 7919 % {m}"),
}
for size, rounds, prime in [(10, 1000, 13), (100, 100, 101), (10000, 1, 10007), (200000, 1, 200003)]:
  for order, (o, l) in ORDER.items():
    o, l = o.format(n=size, m=prime), l.format(n=size, m=prime)
    loop = lambda body: f"0 | Update(x)\n    Repeat({{ {o} = k  [\"key_\" k] | String.Format = key  {body}  Math.Inc(x) }} times: {size})"
    lua_loop = lambda body: f"for x = 0, {size - 1} do local key = \"key_\" .. ({l}) {body} end"
    add(f"keys_{order}_{size}", f"""
  0 | Var(x)  0 | Var(sum)
  Repeat({{
    {{}} | Var(t)
    {loop("x | Update(t key)")}
    {loop("t | Take(key) | ExpectInt | Math.Add(sum) | Update(sum)")}
  }} times: {rounds})
  sum = result""", f"""
  local sum = 0
  for r = 1, {rounds} do
    local t = {{}}
    {lua_loop("t[key] = x")}
    {lua_loop("sum = sum + t[key]")}
  end
  local result = sum""")
for size, rounds in [(10, 1000), (100, 100), (10000, 4)]:
  fill = f"Repeat({{ [\"key_\" x] | String.Format = key  x | Update(t key)  Math.Inc(x) }} times: {size})"
  lua_fill = f"for x = 0, {size - 1} do t[\"key_\" .. x] = x end"
  add(f"replace_{size}", f"""
  0 | Var(x)  {{}} | Var(t)
  Repeat({{ 0 | Update(x)  {fill} }} times: {rounds})
  t | Take("key_7") | ExpectInt = result""", f"""
  local t = {{}}
  for r = 1, {rounds} do {lua_fill} end
  local result = t["key_7"]""")
  add(f"iterate_{size}", f"""
  0 | Var(x)  {{}} | Var(t)  0 | Var(sum)
  {fill}
  Repeat({{ t | ForEach(v k {{ v | ExpectInt | Math.Add(sum) | Update(sum) }}) }} times: {rounds * 2})
  sum = result""", f"""
  local t, sum = {{}}, 0
  {lua_fill}
  for r = 1, {rounds * 2} do for k, v in pairs(t) do sum = sum + v end end
  local result = sum""")

# A key added and the table read in key order, by turns: whatever is put off
# until the order is needed is needed at once. Lua's tables have no order. The
# last and the middle entry are read by a shard of the `run_at` example, so
# those two run only with binaries of it (`--at`). Every key is as long, so
# that the order of the numbers is that of the keys.
FIRST = """
@fn(FirstOf input: Table output: Int params: {} { ForEach(v { v | ExpectInt | Return })  0 })
"""
READS = {
  "count": ("t | Count", ""),
  "first": ("t | FirstOf", FIRST),
  "last": ("t | Bench.At(100)", ""),
  "middle": ("t | Bench.At(50)", ""),
  "all": ("0 | Var(all)  t | ForEach(v { v | ExpectInt | Math.Add(all) | Update(all) })  all", ""),
}
for size, rounds, prime in [(10, 1000, 13), (100, 100, 101), (1000, 4, 1009), (20000, 1, 20011), (200000, 1, 200003)]:
  for order, (o, _) in ORDER.items():
    for read, (r, functions) in READS.items():
      if read != "all" or size <= 1000:
        add(f"turns_{read}_{order}_{size}", f"""
  0 | Var(x)  0 | Var(sum)
  Repeat({{
    {{}} | Var(t)  0 | Update(x)
    Repeat({{
      {o.format(n=size, m=prime)} | Math.Add(1000000) = k  ["key_" k] | String.Format = key  x | Update(t key)
      {r} | Math.Add(sum) | Update(sum)  Math.Inc(x)
    }} times: {size})
  }} times: {rounds})
  sum = result""", None, functions)
# Others of the kind: what was put off or kept, by turns with what undoes it.
for size, rounds in [(10, 1000), (100, 300), (1000, 60), (20000, 4)]:
  fill = f"Repeat({{ x | Math.Multiply(7) | Math.Mod({size}) = k  [\"key_\" k] | String.Format = key  x | Update(t key)  Math.Inc(x) }} times: {size})"
  add(f"turns_copy_{size}", f"""
  0 | Var(x)  {{}} | Var(t)  0 | Var(sum)
  {fill}
  Repeat({{ t | Var(own)  1 | Update(own "key_0x")  own | Count | Math.Add(sum) | Update(sum) }} times: {rounds})
  sum = result""", None)
  add(f"turns_copy_first_{size}", f"""
  0 | Var(x)  {{}} | Var(t)  0 | Var(sum)
  {fill}
  Repeat({{ t | Var(own)  1 | Update(own "a")  own | FirstOf | Math.Add(sum) | Update(sum) }} times: {rounds})
  sum = result""", None, FIRST)
  add(f"turns_mapped_{size}", f"""
  0 | Var(x)  {{}} | Var(t)  0 | Var(sum)
  {fill}
  t | Map({{ExpectInt}}) = made
  Repeat({{ made | Var(own)  1 | Update(own "key_0x")  own | Count | Math.Add(sum) | Update(sum) }} times: {rounds})
  sum = result""", None)
  add(f"turns_batches_{size}", f"""
  0 | Var(x)  0 | Var(sum)  {{}} | Var(t)
  Repeat({{
    Repeat({{ x | Math.Multiply(7919) | Math.Mod(200003) = k  ["key_" k] | String.Format = key  x | Update(t key)  Math.Inc(x) }} times: {max(size // 100, 1)})
    t | FirstOf | Math.Add(sum) | Update(sum)
  }} times: 100)
  sum = result""", None, FIRST)
add("turns_text_lengths", """
  0 | Var(x)  0 | Var(n)
  Repeat({
    x | Math.Mod(2) | Math.Multiply(100000) | Math.Add(5) | ToString = t  t | Count | Math.Add(n) | Update(n)
    Math.Inc(x)
  } times: 50000)
  n = result""", None)

OTTER = """{functions}
@fn(RunSingle input: None output: None params: {{}} {{
  Time.Now = start-time{body}
  Time.Now | Math.Subtract(start-time) = elapsed
  ["Result: " result] | String.Format | Log
  ["Time: " elapsed "s"] | String.Format | Log
  none
}})
@wire(main {{ RunSingle RunSingle }})
@mesh(m)
@schedule(m main)
@run(m)
"""
LUA = """{functions}
local function run()
  local start = os.clock(){body}
  local elapsed = os.clock() - start
  print("Result: " .. tostring(result))
  print(string.format("Time: %.9fs", elapsed))
end
run()
run()
"""


def write(to):
  to.mkdir(parents=True, exist_ok=True)
  for name, (functions, otter, lua_functions, lua) in P.items():
    (to / f"{name}.otr").write_text(OTTER.format(functions=functions, body=otter))
    if lua:
      (to / f"{name}.lua").write_text(LUA.format(functions=lua_functions, body=lua))


def once(command):
  r = subprocess.run(command, capture_output=True, text=True, timeout=300)
  text = r.stdout + r.stderr
  times = re.findall(r"Time: ([0-9.eE+-]+)s", text)
  results = re.findall(r"Result: (\S+)", text)
  if r.returncode or len(times) != 2 or "rror" in text:
    raise RuntimeError(text[-300:])
  return float(times[1]) * 1e3, results[-1] if results else ""


def main():
  p = argparse.ArgumentParser()
  p.add_argument("--run", action="store_true")
  p.add_argument("--cpu", type=int)
  p.add_argument("--trials", type=int, default=9)
  p.add_argument("--only", default="")
  p.add_argument("--lua", default="lua")
  p.add_argument("--shards", default="", help="a Shards 1.x binary, for the .shs files of --programs")
  p.add_argument("--at", action="store_true", help="the binaries are `run_at`: the programs with its shard too")
  p.add_argument("--json")
  p.add_argument("--programs", help="a directory of .otr and .lua files instead of these")
  p.add_argument("rest", nargs="+")
  a = p.parse_args()
  if not a.run:
    return write(Path(a.rest[0]))
  where = Path(a.programs) if a.programs else Path(tempfile.mkdtemp())
  if not a.programs:
    write(where)
  pin = ["taskset", "-c", str(a.cpu)] if a.cpu is not None else []
  columns = [(label, [binary, "run"], "otr") for label, binary in (c.split("=", 1) for c in a.rest)]
  if a.lua:
    columns.append(("lua", [a.lua], "lua"))
  if a.shards:
    columns.append(("shards", [a.shards], "shs"))
  print(f"{'':28}" + "".join(f"{label:>10}" for label, *_ in columns))
  table, broken = {}, []
  for file in sorted(where.glob("*.otr")):
    if a.only and not re.search(a.only, file.stem):
      continue
    if not a.at and "Bench.At" in file.read_text():
      continue
    times, results = {label: [] for label, *_ in columns}, {}
    for _ in range(a.trials):
      for label, command, ext in columns:
        script = file.with_suffix("." + ext)
        if times[label] is None or not script.exists():
          continue
        try:
          ms, result = once([*pin, *command, str(script)])
          times[label].append(ms)
          results[label] = result
        except (RuntimeError, subprocess.TimeoutExpired) as e:
          broken.append(f"{file.stem} {label}: {e}")
          times[label] = None
    if len({r.removesuffix(".0") for r in results.values() if r}) > 1:
      broken.append(f"{file.stem}: results differ: {results}")
    row = {label: statistics.median(t) if t else None for label, t in times.items()}
    table[file.stem] = {label: {"median": row[label], "min": min(t)} for label, t in times.items() if t}
    print(f"{file.stem:28}" + "".join(f"{v:10.3f}" if v else f"{'-':>10}" for v in row.values()), flush=True)
  for b in broken:
    print("BROKEN", b)
  if a.json:
    Path(a.json).write_text(json.dumps(table, indent=1) + "\n")
  sys.exit(bool(broken))


main()
