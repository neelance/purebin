//! Kernel for nixpkgs' `sqlite3` shell (glibc), fetched from
//! cache.nixos.org with its closure (`purebin_fetch::nix`), run twice, one
//! after the other: read-only queries on an embedded database, then a
//! script that creates and writes a new database. See NOTES.md for the
//! shortcuts taken.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_fetch::nix::Closure;
use purebin_posix::run::{Run, Tool};

/// nixpkgs' sqlite (the shell's output), from Hydra's
/// `nixpkgs:unstable:sqlite.aarch64-linux` (build 354663314). Its closure:
/// glibc and zlib.
const SQLITE: &str = "/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin";

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, purebin_net::Net::new());
    let sqlite = downloads.nix().closure(SQLITE);
    // Queries on the embedded database, opened read-only.
    let read = shell(k, "sqlite3-read", sqlite, &["sqlite3", "-readonly", "/data/app.db"], purebin_posix::fs::Tree::empty().file("/data/app.db", include_bytes!("../files/app.db")), include_bytes!("../files/queries.sql"));
    // A new database (in /data, which must exist) and its rollback journal.
    let write = shell(k, "sqlite3-write", sqlite, &["sqlite3", "/data/new.db"], purebin_posix::fs::Tree::empty().dir("/data"), include_bytes!("../files/script.sql"));
    // One after the other: the second starts once the first ended.
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(read), purebin_posix::evaluate(write)], |_, _| {}));
}

/// The shell's run (a tool named `name`) with `argv`, its files `root`
/// (which it writes over in its layer) and the closure at /nix/store, an
/// input (it executes once the store is here), `stdin` on fd 0.
fn shell(k: &mut Kernel, name: &'static str, sqlite: &'static Closure, argv: &[&str], root: purebin_posix::fs::Tree, stdin: &'static [u8]) -> &'static Run {
    // Its closure at /nix/store, where its loader (PT_INTERP), glibc and
    // zlib are, by full path.
    let tool = Tool::at(k, name, sqlite.file("bin/sqlite3"), &["/nix/store"], move |p, fds, files| {
        fds.stdin(stdin);

        purebin_machine::syscalls!(p, {
            // Startup: glibc's loader maps the libraries from the store
            // (mmap of files), glibc sets up its thread and allocator.
            SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
            SET_ROBUST_LIST   => purebin_posix::thread::set_robust_list,
            RSEQ              => purebin_posix::thread::rseq_unavailable,
            PRLIMIT64         => purebin_posix::process::prlimit64,
            GETRANDOM         => purebin_posix::random::getrandom_deterministic,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            // The shell's signal handlers.
            RT_SIGACTION      => purebin_posix::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK    => purebin_posix::signal::rt_sigprocmask_ignore,

            // Identity and time. glibc asks nscd for the user's entry (the
            // shell looks for ~/.sqliterc) over a Unix socket: refused.
            GETPID            => purebin_posix::process::getpid,
            GETUID            => purebin_posix::process::getuid_root,
            GETEUID           => purebin_posix::process::getuid_root,
            SOCKET            => purebin_posix::no_sockets,
            CLOCK_GETTIME     => purebin_posix::time::clock_gettime,

            // Memory.
            BRK               => purebin_posix::mem::brk,
            MMAP              => fds.mmap(),
            MPROTECT          => purebin_posix::ignore,
            MUNMAP            => purebin_posix::mem::munmap,
            MREMAP            => purebin_posix::mem::mremap_copy,

            // The database, its rollback journal and stdin. Shortcuts: fcntl
            // locks are always granted (single process); fchown does nothing
            // (all files are root's); fsync and fdatasync do nothing (files
            // are in RAM).
            OPENAT            => files.openat(),
            FACCESSAT         => files.faccessat(),
            FSTAT             => fds.fstat(),
            NEWFSTATAT        => files.newfstatat(),
            FCNTL             => fds.fcntl(),
            FCHOWN            => fds.fchown_fchmod_ignore(),
            READ              => fds.read(),
            READV             => fds.readv(),
            PREAD64           => fds.pread64(),
            PWRITE64          => fds.pwrite64(),
            LSEEK             => fds.lseek(),
            FSYNC             => fds.fsync(),
            FDATASYNC         => fds.fsync(),
            UNLINKAT          => files.unlinkat(),
            CLOSE             => fds.close(),

            // Output.
            IOCTL             => purebin_posix::console::ioctl_not_a_tty,
            WRITE             => fds.write(),
            WRITEV            => fds.writev(),
            EXIT_GROUP        => purebin_posix::process::exit,
        });
    });
    tool.root(root);
    tool.run(argv, &[sqlite.store().into()])
}
