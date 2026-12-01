//! Kernel for nixpkgs' `sqlite3` shell (glibc), fetched from
//! cache.nixos.org with its closure (`purebin_fetch::nix`). See NOTES.md
//! for the shortcuts taken.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;

/// nixpkgs' sqlite (the shell's output), from Hydra's
/// `nixpkgs:unstable:sqlite.aarch64-linux` (build 354663314). Its closure:
/// glibc and zlib.
const SQLITE: &str = "/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin";

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let sqlite = downloads.nix().closure(SQLITE);
    let p = k.process_at(sqlite.file("bin/sqlite3"), &["sqlite3", "/data/new.db"]);

    // Files (a tree at /, which the program writes over in its layer),
    // file descriptors (stdin, stdout, stderr, open files) and the path
    // syscalls over them.
    let root = sys::fs::Tree::empty();
    // The database is created in /data, which must exist.
    let root = root.dir("/data");
    let fds = sys::fd::Fds::new(p);
    let files = sys::fs::Files::new(fds, root);
    // Its closure at /nix/store, where its loader (PT_INTERP), glibc and
    // zlib are, by full path: a value, so p starts once it's here.
    files.mount("/nix/store", sqlite.store());
    fds.stdin(include_bytes!("../files/script.sql"));

    purebin::syscalls!(p, {
        // Startup: glibc's loader maps the libraries from the store
        // (mmap of files), glibc sets up its thread and allocator.
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SET_ROBUST_LIST   => sys::thread::set_robust_list,
        RSEQ              => sys::thread::rseq_unavailable,
        PRLIMIT64         => sys::process::prlimit64,
        GETRANDOM         => sys::random::getrandom_deterministic,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        // The shell's signal handlers.
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,

        // Identity and time. glibc asks nscd for the user's entry (the
        // shell looks for ~/.sqliterc) over a Unix socket: refused.
        GETPID            => sys::process::getpid,
        GETUID            => sys::process::getuid_root,
        GETEUID           => sys::process::getuid_root,
        SOCKET            => sys::no_sockets,
        CLOCK_GETTIME     => sys::time::clock_gettime,

        // Memory.
        BRK               => sys::mem::brk,
        MMAP              => fds.mmap(),
        MPROTECT          => sys::ignore,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,

        // The database and its rollback journal. Shortcuts: fcntl locks are
        // always granted (single process); fchown does nothing (all files are
        // root's); fsync and fdatasync do nothing (files are in RAM).
        OPENAT            => files.openat(),
        FACCESSAT         => files.faccessat(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        FCNTL             => fds.fcntl(),
        FCHOWN            => fds.fchown_fchmod_ignore(),
        READ              => fds.read(),
        PREAD64           => fds.pread64(),
        PWRITE64          => fds.pwrite64(),
        FSYNC             => fds.fsync(),
        FDATASYNC         => fds.fsync(),
        UNLINKAT          => files.unlinkat(),
        CLOSE             => fds.close(),

        // Output.
        IOCTL             => sys::console::ioctl_not_a_tty,
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        EXIT_GROUP        => sys::process::exit,
    });
    k.exit_code(p);
}
