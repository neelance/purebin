-- Writes about 100 KB: more than a pipe holds (64 KiB), so the writer
-- has to wait for the reader.
for i = 1, 5000 do
  io.write(string.format("line %d: %s\n", i, string.rep("ab", i % 7 + 1)))
end
