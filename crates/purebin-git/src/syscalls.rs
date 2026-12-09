//! The syscall tables of git and its HTTPS helper, as
//! [`Git`](crate::Git) gives them: for a harness that runs git itself
//! (`programs/git-clone`), adding what its other programs need.

use purebin_machine::Process;
use purebin_net::Sockets;
use purebin_posix::fd::Fds;
use purebin_posix::fs::Files;
use purebin_posix::poll::Poll;
use purebin_posix::random::HostEntropy;
use purebin_posix::spawn::Processes;
use purebin_posix::{fs, mem, process, random, signal, thread, time};

/// What git and its helper both get: memory, files, descriptors, ids,
/// threads' basics.
pub fn common(
    p: &'static Process,
    fds: &'static Fds,
    files: &'static Files,
    procs: &'static Processes,
) {
    fs::glibc(p, fds, files);
    purebin_machine::syscalls!(p, {
        MREMAP          => mem::mremap_copy,
        MADVISE         => mem::madvise,
        RT_SIGACTION    => signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,
        GETPID          => process::getpid,
        GETPPID         => procs.getppid(),
        GETUID          => process::getuid_root,
        GETEUID         => process::getuid_root,
        GETGID          => process::getuid_root,
        GETEGID         => process::getuid_root,
        UNAME           => process::uname,
        STATX           => files.statx(),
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
        PREAD64         => fds.pread64(),
        FCNTL           => fds.fcntl(),
        GETDENTS64      => fds.getdents64(),
        DUP             => fds.dup(),
        DUP3            => fds.dup3(),
        FTRUNCATE       => fds.ftruncate(),
        FSYNC           => purebin_posix::ignore,
        FUTEX           => thread::futex,
        EXIT            => thread::exit_thread,
        GETTID          => thread::gettid,
    });
}

/// git-remote-https on top of [`common`]: HTTPS through `sockets` (to the
/// hosts the caller allowed it), the host's clock (certificate dates) and
/// real randomness (TLS keys), threads.
pub fn remote(
    p: &'static Process,
    fds: &'static Fds,
    sockets: &'static Sockets,
    entropy: &'static HostEntropy,
) {
    purebin_fetch::https(p, fds, sockets, entropy);
}

/// git on top of [`common`]: the deterministic clock and randomness
/// (temporary file names), and the programs it starts through `procs`
/// (pipes, fork/exec, waiting); no network.
pub fn git(p: &'static Process, fds: &'static Fds, procs: &'static Processes) {
    let poll = Poll::new(fds);
    purebin_machine::syscalls!(p, {
        CLOCK_GETTIME   => time::clock_gettime,
        GETTIMEOFDAY    => time::gettimeofday,
        GETRANDOM       => random::getrandom_deterministic, // temporary file names
        SOCKET          => purebin_posix::unavailable, // glibc asks nscd first
        PIPE2           => fds.pipe2(),
        PPOLL           => poll.ppoll(),
        PSELECT6        => poll.pselect6(),
        CLONE           => procs.clone(),
        CLONE3          => purebin_posix::unavailable, // glibc then uses clone
        EXECVE          => procs.execve(),
        WAIT4           => procs.wait4(),
        SYSINFO         => process::sysinfo,
        MEMBARRIER      => purebin_posix::unavailable, // none calls it: a barrier on the cores running the process isn't implemented
        SETITIMER       => purebin_posix::ignore, // the progress display's timer (no signals: never fires)
    });
}
