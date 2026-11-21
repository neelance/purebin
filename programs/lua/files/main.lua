-- Word statistics over a data file, plus seeking, stdin and a missing file.
local path = arg[1] or "/data/words.txt"
local f = assert(io.open(path, "r"))
local lines, words, bytes = 0, 0, 0
local freq = {}
for line in f:lines() do
  lines = lines + 1
  bytes = bytes + #line + 1
  for w in line:lower():gmatch("%a+") do
    words = words + 1
    freq[w] = (freq[w] or 0) + 1
  end
end

-- Seeking: the size from the end, then back to the start for the first line.
local size = f:seek("end")
f:seek("set", 0)
local first = f:read("l")
f:close()
print(string.format("%s: %d lines, %d words, %d bytes (seek: %d)", path, lines, words, bytes, size))
print("first line: " .. first)

local list = {}
for w, n in pairs(freq) do list[#list + 1] = { w, n } end
table.sort(list, function(a, b) return a[2] > b[2] or (a[2] == b[2] and a[1] < b[1]) end)
for i = 1, 5 do
  print(string.format("%d. %-6s %d", i, list[i][1], list[i][2]))
end

print("stdin: " .. tostring(io.read("l")))

local missing, err = io.open("/data/missing.txt")
print("missing file: " .. tostring(missing) .. ", " .. tostring(err))

local whole = assert(io.open("/data/words.txt")):read("a")
local _, vowels = whole:gsub("[aeiouAEIOU]", "")
print("vowels: " .. vowels)
