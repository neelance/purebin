for _, p in ipairs({"/data/src/a.txt", "/data/src/b.txt", "/data/link", "/data/src/c.txt"}) do
  local f = io.open(p)
  if f then io.write(p, ": ", f:read("a")) f:close() else print(p .. ": missing") end
end
