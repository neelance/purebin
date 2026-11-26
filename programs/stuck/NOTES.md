# stuck

A test of the kernel's failure path, not of a Linux program: `stuck`
(`user/stuck.c`, static musl, built with zig) creates an empty file
`/out/empty`, prints a line, then reads from a pipe whose write end it
holds itself. Nothing can wake it, so the kernel reports a deadlock and
exits with 103 (`expected_exit`). Exports still reach the host: the empty
file (`expected_files/out/empty`), a file that doesn't exist and a tree
that doesn't exist (an empty listing).

Found by: an empty export (its slice pointer is dangling, `0x1`) made the
kernel clean the data cache at address 0, a kernel fault. Only with
the hypervisor (the default on Apple Silicon): QEMU's emulation ignores
cache maintenance on unmapped addresses, so the accelerated run of
`cargo xtask test stuck` is the test that matters.

No shortcuts: the program needs only these few syscalls.
