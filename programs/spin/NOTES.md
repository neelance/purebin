# spin

Kernel for `bin/spin`: a static program (Rust on musl's pthreads)
that tests preemption rather than a real application. It starts one
thread more than the kernel has cores (`sysconf`, from
`sched_getaffinity`), each spinning on shared words with no syscall in
the loop:

- while the spinners take every core, the main thread sleeps 5 ms: its
  deadline must take a core from one of them;
- then the spinners pass a turn around a ring, three times: the thread
  whose turn it is may have no core, and only the end of a spinner's
  slice gives it one.

Without timer preemption it never finishes (the test times out). With
fewer threads than cores it would finish without any: each would spin
on a core of its own.

No shortcuts beyond `threads`' (no signals, guard pages not enforced).
