//! The syscall tables of git and its HTTPS helper, as
//! [`Git`](crate::Git) gives them: for a harness that runs git itself
//! (`programs/git-clone`), adding what its other programs need.

use purebin_machine::Process;
use purebin_net::Sockets;
use purebin_posix as sys;
use purebin_posix::fd::Fds;
use purebin_posix::fs::Files;
use purebin_posix::random::HostEntropy;
use purebin_posix::spawn::Processes;

/// What git and its helper both get: memory, files, descriptors, ids,
/// threads' basics.
pub fn common(p: &'static Process, fds: &'static Fds, files: &'static Files, procs: &'static Processes) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SET_ROBUST_LIST => sys::thread::set_robust_list,
        RSEQ            => sys::thread::rseq_unavailable,
        PRLIMIT64       => sys::process::prlimit64,
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(), // the loader maps the libraries
        MUNMAP          => sys::mem::munmap,
        MREMAP          => sys::mem::mremap_copy,
        MPROTECT        => sys::ignore,
        MADVISE         => sys::mem::madvise,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        GETPID          => sys::process::getpid,
        GETPPID         => procs.getppid(),
        GETUID          => sys::process::getuid_root,
        GETEUID         => sys::process::getuid_root,
        GETGID          => sys::process::getuid_root,
        GETEGID         => sys::process::getuid_root,
        UNAME           => sys::process::uname,
        IOCTL           => sys::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        NEWFSTATAT      => files.newfstatat(),
        STATX           => files.statx(),
        FACCESSAT       => files.faccessat(),
        FACCESSAT2      => files.faccessat(),
        MKDIRAT         => files.mkdirat(),
        UNLINKAT        => files.unlinkat(),
        RENAMEAT        => files.renameat(),
        RENAMEAT2       => files.renameat(),
        LINKAT          => files.linkat(),
        SYMLINKAT       => files.symlinkat(),
        READLINKAT      => files.readlinkat(),
        FCHMODAT        => files.fchownat_fchmodat_ignore(),
        GETCWD          => files.getcwd(),
        CHDIR           => files.chdir(),
        READ            => fds.read(),
        READV           => fds.readv(),
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        PREAD64         => fds.pread64(),
        LSEEK           => fds.lseek(),
        FCNTL           => fds.fcntl(),
        FSTAT           => fds.fstat(),
        GETDENTS64      => fds.getdents64(),
        CLOSE           => fds.close(),
        DUP             => fds.dup(),
        DUP3            => fds.dup3(),
        FTRUNCATE       => fds.ftruncate(),
        FSYNC           => sys::ignore,
        FUTEX           => sys::thread::futex,
        EXIT            => sys::thread::exit_thread,
        GETTID          => sys::thread::gettid,
        EXIT_GROUP      => sys::process::exit,
    });
}

/// git-remote-https on top of [`common`]: HTTPS through `sockets` (to the
/// hosts the caller allowed it), the host's clock (certificate dates) and
/// real randomness (TLS keys), threads.
pub fn remote(p: &'static Process, fds: &'static Fds, sockets: &'static Sockets, entropy: &'static HostEntropy) {
    let entropy = sys::random::Entropy::open(entropy);
    let poll = sys::poll::Poll::new(fds);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => sys::time::clock_gettime_host, // certificate dates
        GETTIMEOFDAY    => sys::time::gettimeofday_host,
        GETRANDOM       => entropy.getrandom(),           // TLS keys
        SOCKET          => sockets.socket(),
        CONNECT         => sockets.connect(),
        SHUTDOWN        => sockets.shutdown(),
        SENDTO          => sockets.sendto(),
        RECVFROM        => sockets.recvfrom(),
        SETSOCKOPT      => sockets.setsockopt(),
        GETSOCKOPT      => sockets.getsockopt(),
        GETSOCKNAME     => sockets.getsockname(),
        GETPEERNAME     => sockets.getpeername(),
        PPOLL           => poll.ppoll(),
        PSELECT6        => poll.pselect6(),
        EVENTFD2        => poll.eventfd2(),
        CLONE           => sys::thread::clone, // threads only
        CLONE3          => sys::thread::clone3,
    });
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
}

/// git on top of [`common`]: the deterministic clock and randomness
/// (temporary file names), and the programs it starts through `procs`
/// (pipes, fork/exec, waiting); no network.
pub fn git(p: &'static Process, fds: &'static Fds, procs: &'static Processes) {
    let pipes = sys::pipe::Pipes::new(fds);
    let poll = sys::poll::Poll::new(fds);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => sys::time::clock_gettime,
        GETTIMEOFDAY    => sys::time::gettimeofday,
        GETRANDOM       => sys::random::getrandom_deterministic, // temporary file names
        SOCKET          => sys::unavailable, // glibc asks nscd first
        PIPE2           => pipes.pipe2(),
        PPOLL           => poll.ppoll(),
        PSELECT6        => poll.pselect6(),
        CLONE           => procs.clone(),
        CLONE3          => sys::unavailable, // glibc then uses clone
        EXECVE          => procs.execve(),
        WAIT4           => procs.wait4(),
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        SYSINFO         => sys::process::sysinfo,
        MEMBARRIER      => sys::ignore, // one CPU: every barrier holds already
        SETITIMER       => sys::ignore, // the progress display's timer (no signals: never fires)
    });
}
