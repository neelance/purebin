-- The cached action: its argument into /out/said.txt.
local out = io.open("/out/said.txt", "w")
out:write(arg[1] .. "\n")
out:close()
