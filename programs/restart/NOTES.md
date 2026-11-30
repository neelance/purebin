# restart

Kernel for restarting a program inside the kernel (`Program::restart`):
a C program (`user/run.c`) runs 20 times. The harness's `exit_group` handler
restarts the program each time: its threads end, its descriptors close,
its address space and memory are freed, and the binary starts again as a
fresh process with the same syscall table. The program counts its runs in
`/state/count.txt`: `/state` is an output each run starts from (a copy
of the last run's, `Output::continues`; the root itself is put back as
set up at each run). The handler ends the run with its status first
(`sys::process::exit`), so the output is published, then restarts it.
Each run allocates about a megabyte.

The last line checks that restarts give memory back: free memory at the
end must be within 256 KiB of what it was after the first restart. (With
frames not freed, it says "no"; without freeing address spaces at all,
the slots run out after 8 runs.)

`bin/run` is built by xtask from `user/run.c` (zig). `expected.txt` was written by
hand: each line is a fact the kernel must keep.

## Shortcuts taken

- `munmap` does nothing within a run; all memory is freed at the restart.
