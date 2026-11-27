-- The cached action: copies /src/in.txt to /out/copy.txt.
local f = io.open("/src/in.txt", "r")
local s = f:read("a")
f:close()
f = io.open("/out/copy.txt", "w")
f:write(s)
f:close()
io.write("copied: " .. s)
