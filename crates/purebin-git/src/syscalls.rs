//! The syscall tables of git and its HTTPS helper, as
//! [`Git`](crate::Git) gives them: for a harness that runs git itself
//! (`programs/git-clone`), adding what its other programs need.

use purebin_machine::Process;
use purebin_net::Sockets;
use purebin_posix::fd::Fds;
use purebin_posix::fs::Files;
use purebin_posix::random::HostEntropy;
use purebin_posix::spawn::Processes;

/// What git and its helper both get: memory, files, descriptors, ids,
/// threads' basics.
pub fn common(p: &'static Process, fds: &'static Fds, files: &'static Files, procs: &'static Processes) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS => purebin_posix::process::set_tid_address,
        SET_ROBUST_LIST => purebin_posix::thread::set_robust_list,
        RSEQ            => purebin_posix::thread::rseq_unavailable,
        PRLIMIT64       => purebin_posix::process::prlimit64,
        BRK             => purebin_posix::mem::brk,
        MMAP            => fds.mmap(), // the loader maps the libraries
        MUNMAP          => purebin_posix::mem::munmap,
        MREMAP          => purebin_posix::mem::mremap_copy,
        MPROTECT        => purebin_posix::ignore,
        MADVISE         => purebin_posix::mem::madvise,
        RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
        GETPID          => purebin_posix::process::getpid,
        GETPPID         => procs.getppid(),
        GETUID          => purebin_posix::process::getuid_root,
        GETEUID         => purebin_posix::process::getuid_root,
        GETGID          => purebin_posix::process::getuid_root,
        GETEGID         => purebin_posix::process::getuid_root,
        UNAME           => purebin_posix::process::uname,
        IOCTL           => purebin_posix::console::ioctl_not_a_tty,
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
        FSYNC           => purebin_posix::ignore,
        FUTEX           => purebin_posix::thread::futex,
        EXIT            => purebin_posix::thread::exit_thread,
        GETTID          => purebin_posix::thread::gettid,
        EXIT_GROUP      => purebin_posix::process::exit,
    });
}

/// git-remote-https on top of [`common`]: HTTPS through `sockets` (to the
/// hosts the caller allowed it), the host's clock (certificate dates) and
/// real randomness (TLS keys), threads.
pub fn remote(p: &'static Process, fds: &'static Fds, sockets: &'static Sockets, entropy: &'static HostEntropy) {
    let entropy = purebin_posix::random::Entropy::open(entropy);
    let poll = purebin_posix::poll::Poll::new(fds);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => purebin_posix::time::clock_gettime_host, // certificate dates
        GETTIMEOFDAY    => purebin_posix::time::gettimeofday_host,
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
        CLONE           => purebin_posix::thread::clone, // threads only
        CLONE3          => purebin_posix::thread::clone3,
    });
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
}

/// git on top of [`common`]: the deterministic clock and randomness
/// (temporary file names), and the programs it starts through `procs`
/// (pipes, fork/exec, waiting); no network.
pub fn git(p: &'static Process, fds: &'static Fds, procs: &'static Processes) {
    let pipes = purebin_posix::pipe::Pipes::new(fds);
    let poll = purebin_posix::poll::Poll::new(fds);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
        GETTIMEOFDAY    => purebin_posix::time::gettimeofday,
        GETRANDOM       => purebin_posix::random::getrandom_deterministic, // temporary file names
        SOCKET          => purebin_posix::unavailable, // glibc asks nscd first
        PIPE2           => pipes.pipe2(),
        PPOLL           => poll.ppoll(),
        PSELECT6        => poll.pselect6(),
        CLONE           => procs.clone(),
        CLONE3          => purebin_posix::unavailable, // glibc then uses clone
        EXECVE          => procs.execve(),
        WAIT4           => procs.wait4(),
        SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
        SYSINFO         => purebin_posix::process::sysinfo,
        MEMBARRIER      => purebin_posix::ignore, // one CPU: every barrier holds already
        SETITIMER       => purebin_posix::ignore, // the progress display's timer (no signals: never fires)
    });
}
