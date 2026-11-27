-- The cached action: the "version" line of /src/package.json, into
-- /out/result.txt.
local version = "missing"
for line in io.lines("/src/package.json") do
  local v = line:match('^%s*"version":%s*"([^"]+)"')
  if v then version = v break end
end
local out = io.open("/out/result.txt", "w")
out:write("npm " .. version .. "\n")
out:close()
