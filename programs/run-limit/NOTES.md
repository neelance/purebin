# run-limit

Kernel for a tool's limit on executions at once (`Tool::max_executions`).
`bin/nap` (`user/nap.rs`) sleeps 20 ms, then writes `out/<argv[1]>`
in its working directory, `/work`, where the tools' setup puts it.
While its thread sleeps no thread can run, so the graph's evaluator
starts the next run that must execute, up to the tool's limit (by
default the number of cores).

Two tools of the same binary, each with four runs (`a` to `d`), none of
them cached (the plain engine: every run executes). The first tool is
limited to two at once: its other runs wait (the tool is an input of a
run waiting to execute, ready while it has room). `c` and `d` are runs
of a stage made from the limited one, which is under the same limit. The
second has room for all four (its limit is set, so the output doesn't
depend on the host's cores), and its `nanosleep` ends once all four
called it, not after 20 ms: on a busy host starting four takes longer.
If fewer ran at once, the kernel would report a deadlock. The output is
each tool's count of executions and the most there were at once
(`Tool::most_at_once`), then how many of each tool's runs wrote in
`/work`: the limited tool's last two runs reuse processes set up for its
first two, and start where their setup put them too.

## Where the binary comes from

`user/nap.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).
