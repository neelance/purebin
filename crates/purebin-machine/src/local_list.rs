// The handlers that run under their domain's lock alone, without the
// kernel lock (`syscall::LOCAL`): `f!` a plain handler's path, `m!` a
// bound handler's module, type and method (its closure, in the module's
// `handlers`). Each touches only the calling process's state and memory,
// the thread table (futex waits) and the clocks. A handler with a path
// that needs more asks for the kernel lock there (`Ctx::kernel_lock`).
// Included by `syscall.rs` (the names `core::any::type_name` gives) and
// by `crates/purebin-all` (which checks that every path names a handler).
&[
    // Memory.
    f!(purebin_posix::mem::mmap),
    f!(purebin_posix::mem::munmap),
    f!(purebin_posix::mem::madvise),
    f!(purebin_posix::mem::brk),
    f!(purebin_posix::mem::mremap_copy),
    m!(purebin_posix::fd, Fds, mmap),
    f!(purebin_posix::ignore),
    f!(purebin_posix::unavailable),
    // Threads.
    f!(purebin_posix::thread::futex),
    f!(purebin_posix::thread::gettid),
    f!(purebin_posix::thread::sched_yield),
    f!(purebin_posix::thread::set_robust_list),
    // Signals: the process's handlers and masks.
    f!(purebin_posix::signal::rt_sigaction),
    f!(purebin_posix::signal::rt_sigprocmask_ignore),
    // Who it is, clocks.
    f!(purebin_posix::process::getpid),
    f!(purebin_posix::process::getuid_root),
    f!(purebin_posix::process::capget_none),
    f!(purebin_posix::process::sched_getparam_other),
    f!(purebin_posix::process::sched_getscheduler_other),
    f!(purebin_posix::process::sched_getaffinity_one_cpu),
    f!(purebin_posix::time::clock_gettime),
    f!(purebin_posix::time::clock_getres),
    f!(purebin_posix::time::gettimeofday),
]
