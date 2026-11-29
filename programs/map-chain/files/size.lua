-- The second step: the size of the header gen wrote, and its first field.
-- `lua /tool/size.lua /dir/name.h` writes /out/name.size.
io.stdout:setvbuf("no")
local path = arg[1]
local f = assert(io.open(path, "r"))
local s = f:read("a")
f:close()
local name = path:match("([^/]+)%.h$")
local field = s:match("// FIELD ([^\n]*)") or "-"
local o = assert(io.open("/out/" .. name .. ".size", "w"))
o:write(#s .. " bytes, first field " .. field .. "\n")
o:close()
