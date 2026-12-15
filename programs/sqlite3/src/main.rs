//! Kernel for nixpkgs' `sqlite3` shell (glibc), fetched from
//! cache.nixos.org with its closure (`purebin_fetch::nix`), run twice, one
//! after the other: read-only queries on an embedded database, then a
//! script that creates and writes a new database. See NOTES.md for the
//! shortcuts taken.

#![no_std]
#![no_main]

use purebin_fetch::download::Downloads;
use purebin_fetch::nix::Closure;
use purebin_machine::{Failure, Kernel};
use purebin_net::Net;
use purebin_posix::fs::Tree;
use purebin_posix::{fs, mem, process, random, signal, time};
use purebin_run::{Run, Tool};

/// nixpkgs' sqlite (the shell's output), from Hydra evaluation 1832688 of `nixpkgs:unstable`. Its closure is glibc
/// and zlib.
const SQLITE: &str = purebin_fetch::pin!(aarch64: "/nix/store/i6fk2nqxjy27jdsbz6k3z7h2wzmx4181-sqlite-3.54.0-bin", x86_64: "/nix/store/79pmwzd5ic5q6vw0d99mg6arps0yyzlj-sqlite-3.54.0-bin");

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = Downloads::new(k, cache, net);
    let sqlite = downloads.nix().closure(SQLITE);
    // Queries on the embedded database, opened read-only.
    let read = shell(
        k,
        sqlite,
        &["-readonly", "/data/app.db"],
        Tree::empty().file("/data/app.db", include_bytes!("../files/app.db")),
        include_bytes!("../files/queries.sql"),
    );
    // A new database (in /data, which must exist) and its rollback journal.
    let write = shell(
        k,
        sqlite,
        &["/data/new.db"],
        Tree::empty().dir("/data"),
        include_bytes!("../files/script.sql"),
    );
    // The second starts once the first ended.
    async move {
        purebin_run::wait(read).await?;
        purebin_run::wait(write).await
    }
}

/// The shell's run, a tool of its own, with arguments `args` and `stdin` on
/// fd 0. Its files are `root`, which it writes over in its layer, and the
/// closure at /nix/store, an input: it executes once the store is here.
fn shell(
    k: &mut Kernel,
    sqlite: &'static Closure,
    args: &[&str],
    root: Tree,
    stdin: &'static [u8],
) -> &'static Run {
    // Its loader (PT_INTERP), glibc and zlib are named by full path in the
    // store.
    let tool = Tool::new(
        k,
        sqlite.file("bin/sqlite3"),
        move |p, fds, files| {
            fds.stdin(stdin);

            fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                // Startup: glibc's loader maps the libraries from the store
                // (mmap of files), glibc sets up its thread and allocator.
                GETRANDOM       => random::getrandom,
                // The shell's signal handlers.
                RT_SIGACTION    => signal::rt_sigaction_ignore,
                RT_SIGPROCMASK  => signal::rt_sigprocmask_ignore,

                // Identity and time. glibc asks nscd for the user's entry (the
                // shell looks for ~/.sqliterc) over a Unix socket: refused.
                GETPID          => process::getpid,
                GETUID          => process::getuid_root,
                GETEUID         => process::getuid_root,
                SOCKET          => purebin_posix::no_sockets,
                CLOCK_GETTIME   => time::clock_gettime,

                MREMAP          => mem::mremap_copy,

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
    tool.mount_read_only("/nix/store", sqlite.store())
        .mount("/", root)
        .run(args)
}
