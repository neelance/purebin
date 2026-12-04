# run-limit

Kernel for a tool's limit on executions at once (`Tool::max_executions`).
`bin/nap` (`user/nap.c`) sleeps 20 ms, then writes `/out/<argv[1]>`.
While its thread sleeps no thread can run, so the graph's evaluator
starts the next run that must execute. Without a limit, every run waiting
to execute starts like this: four Node processes at once would need more
threads than the kernel has (`MAX_THREADS`).

Two tools of the same binary, each with four runs (`a` to `d`), none of
them cached (the plain engine: every run executes). The first tool is
limited to two at once: its other runs wait (the tool is an input of a
run waiting to execute, ready while it has room). The second has no
limit. The output is each tool's count of executions and the most there
were at once (`Tool::most_at_once`).

## Where the binary comes from

`user/nap.c`, built by xtask with zig when it changed (`bin/`
isn't in the repository).
