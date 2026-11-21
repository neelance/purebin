-- Interpreter-heavy workloads (calls, tables, strings, GC), timed with os.clock.
local function time(name, f)
  local t0 = os.clock()
  local check = f()
  print(string.format("%-8s %8.1f ms  (check %s)", name, (os.clock() - t0) * 1000, tostring(check)))
end

time("fib", function()
  local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end
  return fib(27)
end)

time("sort", function()
  local t, x = {}, 12345
  for i = 1, 200000 do x = (x * 1103515245 + 12345) % 2147483648; t[i] = x end
  table.sort(t)
  return t[1]
end)

time("strings", function()
  local parts = {}
  for i = 1, 100000 do parts[#parts + 1] = string.format("%05d:%s", i, ("x"):rep(i % 7)) end
  local s = table.concat(parts, ",")
  local n = 0
  for _ in s:gmatch("%d+:x+") do n = n + 1 end
  return n
end)
