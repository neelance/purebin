# restart

Kernel for running a program again and again: a C program
(`user/run.c`) is a tool, run 20 times, one run after another
(`purebin_timeline::sequence`), each told its number as its argument.
Each run is an execution in the tool's pooled image: its threads end,
its descriptors close, its address space and memory are freed, and the
next execution starts the binary again with the same syscall table. The
program prints its number. Each run allocates about a megabyte.

The last line checks that the runs give memory back: free memory at the
end must be within 256 KiB of what it was after the second run. (With
frames not freed, it says "no"; without freeing address spaces at all,
the slots run out after 8 runs.)

`bin/run` is built by xtask from `user/run.c` (zig). `expected.txt` was written by
hand: each line is a fact the kernel must keep.

## Shortcuts taken

- `munmap` does nothing within a run; all memory is freed when the run ends.
