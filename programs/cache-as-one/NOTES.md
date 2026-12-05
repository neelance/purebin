# cache-as-one

Kernel for an input cached as one (`fs::cache_as_one`, a variable marked so). `copy`
(`cache-hits`' binary, linked: it reads `/src/in.txt` and writes
`/copy.txt`) is run by two tools over the same input at `/src`; the
second caches it as one. The output shows what each run's result read
of `/src` (`Run::last_reads`): the plain one each path (the directory,
`in.txt`'s contents), the other one entry, a digest of the tree's
identity (`whole`).

Then `/src/other.txt`, which neither reads, changes: the plain run's
result stands (what it read is the same), the other executes again (it
read all of `/src`).

For a tool whose executions read thousands of files of an input that
changes rarely and as a whole (a Node tool's `node_modules`): a hit is
then checked with one comparison, and its record has one entry.
