-- The cached action: what /src/README and /src/CONTRIBUTING.md say, into
-- /out/result.txt.
local function first_line(path)
  local f = io.open(path, "r")
  if not f then return "missing" end
  local s = f:read("l") or ""
  f:close()
  return s
end
local out = io.open("/out/result.txt", "w")
out:write("README: " .. first_line("/src/README") .. "\n")
out:write("CONTRIBUTING.md: " .. first_line("/src/CONTRIBUTING.md") .. "\n")
out:close()
