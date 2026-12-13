# stuck-after-wait

`programs/stuck`'s binary, started at boot, awaited by setup's `async`
block after `purebin_run::first_failure` of two codes (a wait for
each): one known from the start (1) and one that never is, a node that
says `WaitsOutside` (as a download waiting for an answer). The first
makes the answer known, in a step that also asked the second.

What it checks: once it has its answer, no wait is pending and
nothing steps the evaluator, so what its last step said (a node waits
for the outside) is about goals gone. The kernel must not stay up for
it: the process deadlocks on purpose, and the kernel reports it and
exits with 103 (`expected_exit`).

The two nodes each have a field: nodes are told apart by address, and
two zero-sized ones leaked share one, so the walk would list one of
them.
