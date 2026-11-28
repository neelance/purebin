io.stdout:setvbuf("no")
for _, p in ipairs({"/data/src/a.txt", "/data/src/b.txt", "/data/link", "/data/src/c.txt"}) do
  local f = io.open(p)
  if f then io.write(p, ": ", f:read("a")) f:close() else print(p .. ": missing") end
end
-- A source edited between two reads of one run (the harness edits it in
-- this unlinkat): the run keeps the tree it was given.
local function show(p)
  local f = io.open(p)
  io.write(p, ": ", f:read("a"))
  io.flush() -- before the harness prints, in the unlinkat
  f:close()
end
show("/src/a.txt")
os.remove("/edit-the-source")
show("/src/a.txt")
