# stuck-after-wait

What it checks: a goal nobody needs any more doesn't keep the kernel
up. A node that waits for the outside (as a download waiting for an
answer) is asked in a step and then dropped as a goal; once no wait is
pending, nothing steps the evaluator, and what its last step said (a
node waits for the outside) is about goals gone. The kernel must not
stay up for it.

How: setup's `async` block races two waits, polled in the same step:
one for a code known from the start (1), one for a node that says
`WaitsOutside` and never has a code. The first answers, the race takes
it, and both waits are dropped (the second's goal with it). Then it
awaits `programs/stuck`'s binary, started at boot, which deadlocks on
purpose (it reads from a pipe whose write end it holds): the kernel
reports the deadlock and exits with 103 (`expected_exit`).

The two nodes each have a field: nodes are told apart by address, and
two zero-sized ones leaked share one, so the walk would list one of
them.
