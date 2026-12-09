# behind-failure

A program behind a failed run. The tool "fail" (`user/fail.c`) writes
`/made.txt` and exits 2; the tool `show` (`user/show.c`) mounts
that run's output at `/made` and would print it. A run's output is ready
only after a success (`Run::output`), so `show`'s run never executes and its
status, the kernel's exit code, never becomes known. With no thread left,
the kernel names what failed (`Node::failed`: "`fail` (fail) failed
(exit 2)") and exits with 105 (`EXIT_BEHIND_FAILURE`), telling it apart
from a deadlock (103). It uses the action cache: its proxy, a helper
process (`Process::helper`), waits for the host for as long as the
kernel runs, which mustn't keep the kernel waiting behind the failure.

A harness that wants the failure's own status as its exit code says so:
`first_failure(&[made, p])`.

The binaries are built by xtask from `user/*.c` (zig).
