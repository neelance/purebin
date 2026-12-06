//! Kernel for nixpkgs' `sqlite3` shell (glibc), fetched from
//! cache.nixos.org with its closure (`purebin_fetch::nix`), run twice, one
//! after the other: read-only queries on an embedded database, then a
//! script that creates and writes a new database. See NOTES.md for the
//! shortcuts taken.

#![no_std]
#![no_main]

use purebin_fetch::nix::Closure;
use purebin_machine::Kernel;
use purebin_run::{Run, Tool};

/// nixpkgs' sqlite (the shell's output), from Hydra's
/// `nixpkgs:unstable:sqlite.aarch64-linux` (build 354663314). Its closure:
/// glibc and zlib.
const SQLITE: &str = "/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin";

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let net = purebin_net::Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let sqlite = downloads.nix().closure(SQLITE);
    // Queries on the embedded database, opened read-only.
    let read = shell(
        k,
        sqlite,
        &["-readonly", "/data/app.db"],
        purebin_posix::fs::Tree::empty().file("/data/app.db", include_bytes!("../files/app.db")),
        include_bytes!("../files/queries.sql"),
    );
    // A new database (in /data, which must exist) and its rollback journal.
    let write = shell(
        k,
        sqlite,
        &["/data/new.db"],
        purebin_posix::fs::Tree::empty().dir("/data"),
        include_bytes!("../files/script.sql"),
    );
    // One after the other: the second starts once the first ended.
    k.exit_code(purebin_machine::exit_code::phases(
        &[purebin_run::evaluate(read), purebin_run::evaluate(write)],
        |_, _| {},
    ));
}

/// The shell's run (a tool of its own) with arguments `args`, its files `root`
/// (which it writes over in its layer) and the closure at /nix/store, an
/// input (it executes once the store is here), `stdin` on fd 0.
fn shell(
    k: &mut Kernel,
    sqlite: &'static Closure,
    args: &[&str],
    root: purebin_posix::fs::Tree,
    stdin: &'static [u8],
) -> &'static Run {
    // Its closure at /nix/store, where its loader (PT_INTERP), glibc and
    // zlib are, by full path.
    let tool = Tool::new(
        k,
        sqlite.file("bin/sqlite3"),
        &["/nix/store"],
        move |p, fds, files| {
            fds.stdin(stdin);

            purebin_posix::fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                // Startup: glibc's loader maps the libraries from the store
                // (mmap of files), glibc sets up its thread and allocator.
                GETRANDOM       => purebin_posix::random::getrandom_deterministic,
                // The shell's signal handlers.
                RT_SIGACTION    => purebin_posix::signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,

                // Identity and time. glibc asks nscd for the user's entry (the
                // shell looks for ~/.sqliterc) over a Unix socket: refused.
                GETPID          => purebin_posix::process::getpid,
                GETUID          => purebin_posix::process::getuid_root,
                GETEUID         => purebin_posix::process::getuid_root,
                SOCKET          => purebin_posix::no_sockets,
                CLOCK_GETTIME   => purebin_posix::time::clock_gettime,

                // Memory.
                MREMAP          => purebin_posix::mem::mremap_copy,

                // The database, its rollback journal and stdin. Shortcuts: fcntl
                // locks are always granted (single process); fchown does nothing
                // (all files are root's); fsync and fdatasync do nothing (files
                // are in RAM).
                FCNTL           => fds.fcntl(),
                FCHOWN          => fds.fchown_fchmod_ignore(),
                PREAD64         => fds.pread64(),
                PWRITE64        => fds.pwrite64(),
                FSYNC           => fds.fsync(),
                FDATASYNC       => fds.fsync(),
                UNLINKAT        => files.unlinkat(),
            });
        },
    );
    tool.root(root);
    tool.run(args, &[sqlite.store().into()])
}
