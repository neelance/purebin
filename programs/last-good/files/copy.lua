-- Copies the file arg[1] to /out/in.txt; fails (exit 1) if it says "fail".
local f = assert(io.open(arg[1], "r"))
local s = f:read("a")
f:close()
if s:find("fail") then
  io.stderr:write("copy: failing on purpose\n")
  os.exit(1)
end
local o = assert(io.open("/out/in.txt", "w"))
o:write(s)
o:close()
