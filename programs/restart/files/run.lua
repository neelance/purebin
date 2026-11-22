-- One run: count the runs in a file (the file system outlives the program),
-- allocate about a megabyte, print the run number, exit.
local f = io.open("/state/count.txt", "r")
local n = f and tonumber(f:read("a")) or 0
if f then f:close() end
n = n + 1
local t = {}
for i = 1, 20000 do t[i] = string.rep("x", 40) .. i end
f = io.open("/state/count.txt", "w")
f:write(tostring(n))
f:close()
print("run " .. n .. ", " .. #t .. " strings")
