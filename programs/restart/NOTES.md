# restart

Kernel for running a program again inside the kernel
(`Program::rerun`): a C program (`user/run.c`) runs 20 times. After
each run, the harness (`purebin_timeline::steps`) gives it its next run
number as its argument (`Program::set_argv`) and reruns it: its threads
have ended, its descriptors closed, its address space and memory are
freed, and the binary starts again as a fresh process with the same
syscall table. The program prints its number. Each run allocates about
a megabyte.

The last line checks that reruns give memory back: free memory at the
end must be within 256 KiB of what it was after the second run. (With
frames not freed, it says "no"; without freeing address spaces at all,
the slots run out after 8 runs.)

`bin/run` is built by xtask from `user/run.c` (zig). `expected.txt` was written by
hand: each line is a fact the kernel must keep.

## Shortcuts taken

- `munmap` does nothing within a run; all memory is freed when the run ends.
