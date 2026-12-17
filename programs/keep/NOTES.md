# keep

Two runs of last-ready's tool "copy" (copies `/in.txt` to `/in.txt`),
each over a source of its own. `kept` is served with
`purebin_run::keep`: a goal for as long as the kernel runs. `waited` is
only waited for (`first_failure`), so it's a goal only until it has its
result.

Once both have results, both sources change, and setup's block waits
for a step that moves nothing (`until` of no nodes). By then the kept
run has started again, as nothing but the server needs it; the waited
one isn't needed any more, so it isn't executed again and keeps its old
output. Then the block waits for the kept run's result: that wait drops
its own goal when it answers, and the run stays needed, as a dashboard
shows it.

The kernel exits once setup's block has its code, though the kept run's
server never answers: a server's code isn't the kernel's.
