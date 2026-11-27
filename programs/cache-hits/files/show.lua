-- Shows what b published.
local f = io.open("/b/copy.txt", "r")
io.write("b published: " .. f:read("a"))
f:close()
