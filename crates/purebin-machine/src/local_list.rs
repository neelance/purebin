// The handlers that run under their domain's lock alone, without the
// kernel lock (`syscall::LOCAL`): `f!` a plain handler's path, `m!` a
// bound handler's module, type and method (its closure, in the module's
// `handlers`). Each touches only the calling process's state and memory,
// its domain's own open files (`purebin_posix::fd::OpenFile::local`), the
// thread table (futex and readiness waits) and the clocks. A handler with a path
// that needs more asks for the kernel lock there (`Ctx::kernel_lock`).
// Included by `syscall.rs` (the names `core::any::type_name` gives) and
// by `crates/purebin-all` (which checks that every path names a handler).
// `programs/files` prints whether a plain and a bound one matched: a
// change in `type_name`'s format would make them all non-local, slower
// and with no other error.
&[
    // Memory.
    f!(purebin_posix::mem::mmap),
    f!(purebin_posix::mem::munmap),
    f!(purebin_posix::mem::madvise),
    f!(purebin_posix::mem::brk),
    f!(purebin_posix::mem::mremap_copy),
    m!(purebin_posix::fd, Fds, mmap),
    f!(purebin_posix::ignore),
    // Descriptors: a domain's own files (`OpenFile::local`); `Fds::get`
    // asks for the kernel lock for any other.
    m!(purebin_posix::fd, Fds, read),
    m!(purebin_posix::fd, Fds, write),
    m!(purebin_posix::fd, Fds, readv),
    m!(purebin_posix::fd, Fds, pread64),
    m!(purebin_posix::fd, Fds, lseek),
    m!(purebin_posix::fd, Fds, writev),
    m!(purebin_posix::fd, Fds, close),
    m!(purebin_posix::fd, Fds, fstat),
    m!(purebin_posix::fd, Fds, fcntl),
    m!(purebin_posix::poll, Poll, eventfd2),
    m!(purebin_posix::poll, Poll, epoll_create1),
    m!(purebin_posix::poll, Poll, epoll_ctl),
    m!(purebin_posix::poll, Poll, epoll_pwait),
    f!(purebin_posix::unavailable),
    // Threads.
    f!(purebin_posix::thread::futex),
    f!(purebin_posix::thread::exit_thread),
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
    f!(purebin_posix::process::sched_getaffinity_all_cpus),
    f!(purebin_posix::time::clock_gettime),
    f!(purebin_posix::time::clock_getres),
    f!(purebin_posix::time::gettimeofday),
]
