//! Kernel for Alpine's git (dynamically linked, musl), run on local
//! commands only: no other program is started (that needs spawn/exec, see
//! docs/PROCESSES.md). git, musl's loader, zlib and pcre2 come from
//! Alpine's packages, pinned by SHA-256, downloaded once and cached. A
//! script runs one git command after another in a repository in RAM.
//! See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::sys::fs::Ram;
use purebin::{Kernel, Program, Subsystem, println, sys};

purebin::entry!(setup);

const ALPINE: &str = "https://dl-cdn.alpinelinux.org/alpine/v3.24/main/aarch64";
const GIT: (&str, &str) = ("git-2.54.1-r0.apk", "6a9dc5e00013a8daecedd1c2951ec16fc69f0e5ade6847db81e86a9e658323b7");
const MUSL: (&str, &str) = ("musl-1.2.6-r3.apk", "2e17864102278d9049c3a56f1bceed9e8cf287065617e579325123443daed8a5");
const ZLIB: (&str, &str) = ("zlib-1.4-r0.apk", "d3e30d012a3445222b0b4a28f1d4d97ce67387f8b48561921111696da174f0de");
const PCRE2: (&str, &str) = ("pcre2-10.49-r0.apk", "03efd0b29f7f38deb10a9ccb54f56e19683eb7ac27eb1f347e6dbd2e59ea000d");

/// The commands, run one after another (before each, the script may
/// write files).
const STEPS: &[&[&str]] = &[
    &["git", "--version"],
    &["git", "init", "-q", "-b", "main", "/repo"],
    &["git", "-C", "/repo", "add", "hello.txt"],
    &["git", "-C", "/repo", "commit", "-q", "-m", "First commit"],
    &["git", "-C", "/repo", "status", "--short"],
    &["git", "-C", "/repo", "add", "hello.txt", "notes/todo.txt"],
    &["git", "-C", "/repo", "commit", "-q", "-m", "Second commit"],
    &["git", "-C", "/repo", "log", "--format=%H %an %s"],
    &["git", "-C", "/repo", "cat-file", "-p", "HEAD^{tree}"],
    &["git", "-C", "/repo", "diff", "--stat", "HEAD~1", "HEAD"],
];

fn setup(k: &mut Kernel) {
    let cache = sys::cache::open(purebin::host_cache!());
    let downloads = sys::download::Downloads::new(k, cache, sys::net::Net::new(), purebin::host_entropy!());
    downloads.allow(purebin::outbound!("dl-cdn.alpinelinux.org", 443));
    let pkg = |(file, sha): (&'static str, &str)| downloads.archive(leak(alloc::format!("{ALPINE}/{file}")), sha);
    let (git, musl, zlib, pcre2) = (pkg(GIT), pkg(MUSL), pkg(ZLIB), pkg(PCRE2));

    let p = k.program_later(STEPS[0]);
    git.binary_for(p, "usr/bin/git");
    // The loader, libc and libraries: musl's loader searches the
    // directories /etc/ld-musl-aarch64.path lists.
    p.start_after(musl).start_after(zlib).start_after(pcre2);
    p.env(&["HOME=/root", "GIT_CONFIG_NOSYSTEM=1", "GIT_AUTHOR_DATE=2026-01-01T12:00:00Z", "GIT_COMMITTER_DATE=2026-01-01T12:00:00Z"]);

    let root = Ram::new();
    root.file("/etc/ld-musl-aarch64.path", b"/lib\n/pkg/zlib\n/pkg/pcre2\n");
    // Who commits, and no background maintenance (it would start a process).
    root.file("/root/.gitconfig", b"[user]\n\tname = Ada\n\temail = ada@example.com\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n");
    root.dir("/tmp");
    let fds = sys::fd::Fds::new();
    let files = sys::fs::Files::new(fds, root);
    files.mount("/dev", sys::fs::Dev::new());
    files.mount("/lib", musl.tree("lib"));
    files.mount("/pkg/zlib", zlib.tree("usr/lib"));
    files.mount("/pkg/pcre2", pcre2.tree("usr/lib"));
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        BRK             => sys::mem::brk,
        MMAP            => fds.mmap(), // the loader maps the libraries
        MUNMAP          => sys::mem::munmap,
        MPROTECT        => sys::ignore,
        RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
        CLOCK_GETTIME   => sys::time::clock_gettime,
        GETRANDOM       => sys::random::getrandom_deterministic, // temporary file names
        GETPID          => sys::process::getpid,
        GETEUID         => sys::process::getuid_root,
        IOCTL           => sys::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        NEWFSTATAT      => files.newfstatat(),
        FACCESSAT       => files.faccessat(),
        MKDIRAT         => files.mkdirat(),
        UNLINKAT        => files.unlinkat(),
        RENAMEAT        => files.renameat(),
        LINKAT          => files.linkat(), // no hard links: git renames instead
        SYMLINKAT       => files.symlinkat(),
        READLINKAT      => files.readlinkat(),
        FCHMODAT        => files.fchownat_fchmodat_ignore(),
        GETCWD          => files.getcwd(),
        CHDIR           => files.chdir(),
        READ            => fds.read(),
        WRITE           => fds.write(),
        WRITEV          => fds.writev(),
        PREAD64         => fds.pread64(),
        LSEEK           => fds.lseek(),
        FCNTL           => fds.fcntl(),
        FSTAT           => fds.fstat(),
        GETDENTS64      => fds.getdents64(),
        CLOSE           => fds.close(),
        EXIT_GROUP      => sys::process::exit,
    });

    let script: &'static Script = alloc::boxed::Box::leak(alloc::boxed::Box::new(Script { p, root, step: Cell::new(0) }));
    purebin::register_subsystem(script);
}

fn leak(s: alloc::string::String) -> &'static str {
    alloc::boxed::Box::leak(s.into_boxed_str())
}

/// Runs the next command once git has exited.
struct Script {
    p: &'static Program,
    root: &'static Ram,
    step: Cell<usize>,
}

impl Subsystem for Script {
    fn idle(&self) -> bool {
        let Some(status) = self.p.exit_status() else { return false };
        let n = self.step.get();
        if status != 0 {
            println!("-- `{}` failed (exit {status})", STEPS[n].join(" "));
            purebin::exit(1);
        }
        let n = n + 1;
        self.step.set(n);
        if n == STEPS.len() {
            println!("-- done");
            purebin::exit(0);
        }
        match n {
            2 => {
                self.root.file("/repo/hello.txt", b"Hello, git!\n");
            }
            5 => {
                self.root.file("/repo/hello.txt", b"Hello, git!\nA second line.\n");
                self.root.file("/repo/notes/todo.txt", b"- spawn/exec\n");
            }
            _ => {}
        }
        println!("$ {}", STEPS[n].join(" "));
        self.p.set_argv(STEPS[n]);
        self.p.restart();
        true
    }
}
