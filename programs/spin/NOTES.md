# spin

Kernel for `bin/spin`: a static C program (musl pthreads via `zig cc`)
that tests preemption rather than a real application. Two threads wait
for each other by spinning on an atomic flag, with no syscall in the
loop:

- the worker spins until the main thread, which sleeps 5 ms first, sets
  `go`: the sleeper's deadline must interrupt the worker (the timer is
  armed for it);
- then the main thread spins until the worker sets `done`: the end of the
  main thread's slice must interrupt it.

Without timer preemption it never finishes (the test times out).

No shortcuts beyond `threads`' (no signals, guard pages not enforced).
