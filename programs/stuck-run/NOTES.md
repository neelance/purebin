# stuck-run

`programs/stuck`'s binary (`bin/stuck` links to it) as a run of a tool
on a `Source` mounted at `/src`: the run's status is the kernel's exit
code. The program deadlocks on purpose (it reads from a pipe whose write
end it holds), so its execution never ends.

What it checks: the kernel reports the deadlock and exits with 103
(`expected_exit`). A run waiting for its execution says `Waits` from its
`advance` (it would cancel the execution if something it read changed,
but nothing outside the kernel can change a `Source`); only a live input
(a host directory) or an aborted run's retry keep the kernel up.

(It was `stuck-rule`, a rule over the same program, until rules were
merged into runs: a rule used to say it waited for something outside
the kernel whenever it was needed, so a stuck kernel with a rule spun
forever.)
