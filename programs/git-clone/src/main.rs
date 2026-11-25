//! Kernel for Alpine's git: `git clone --depth 1` of a GitHub repository
//! over HTTPS, then everyday commands in the clone (commit with a hook,
//! an alias, fsck, gc, maintenance, submodule, a local clone, fetch). git
//! starts other programs with fork and exec (`sys::spawn`): git itself,
//! its HTTPS helper, its shell scripts and busybox's `sh` and applets.
//! What each exec runs is decided here, and only the HTTPS helper may
//! reach the network. git, busybox and the libraries come from Alpine's
//! packages, pinned by SHA-256, downloaded once and cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use purebin::sys::fd::Fds;
use purebin::sys::fs::{FileSystem, Files, Ram};
use purebin::sys::net::{Net, Sockets};
use purebin::syscall::Errno;
use purebin::{Kernel, Program, StartSignal, Subsystem, print, println, sys};

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

const ALPINE: &str = "https://dl-cdn.alpinelinux.org/alpine/v3.24/main/aarch64";
const GIT: (&str, &str) = ("git-2.54.1-r0.apk", "6a9dc5e00013a8daecedd1c2951ec16fc69f0e5ade6847db81e86a9e658323b7");
const MUSL: (&str, &str) = ("musl-1.2.6-r3.apk", "2e17864102278d9049c3a56f1bceed9e8cf287065617e579325123443daed8a5");
const BUSYBOX: (&str, &str) = ("busybox-1.37.0-r31.apk", "18e3490a6f024004b2b13dd4b54bd50ccd82894938023b2d4eab389a4edcba70");
const CA_CERTS: (&str, &str) = ("ca-certificates-bundle-20261020-r0.apk", "d0a573c27d337c369ad3abe3f39f09ffe67b95af23861577a8d134738375176a");
/// Libraries (each package's `usr/lib`, mounted at `/pkg/<n>`): git's
/// (zlib, pcre2, expat, curl) and curl's.
const LIBS: &[(&str, &str)] = &[
    ("zlib-1.4-r0.apk", "d3e30d012a3445222b0b4a28f1d4d97ce67387f8b48561921111696da174f0de"),
    ("pcre2-10.49-r0.apk", "03efd0b29f7f38deb10a9ccb54f56e19683eb7ac27eb1f347e6dbd2e59ea000d"),
    ("libexpat-2.10.0-r0.apk", "99144fe0b1bb9316a3bc30c38707996767806661f4a0456fcf4565ac92e79b0f"),
    ("libcurl-8.23.0-r0.apk", "64ae89f6e5d318ed5209778232191806ce49644ce9e09540b7d7830a5330d127"),
    ("libssl3-3.5.9-r1.apk", "4aff30f84e7ac922b026f8b2dd574d91bb3bb01d22767a8a9a0a10c5ef64a44b"),
    ("libcrypto3-3.5.9-r1.apk", "58ea027d8bd64fffac7d2106a9034341d6735387298a5e01b551429c73a13c71"),
    ("brotli-libs-1.2.1-r0.apk", "f802b9d5a329c216f02e73607cb8f662c434767e41686367ac0afcf6d0d45d64"),
    ("c-ares-1.34.9-r0.apk", "1bda7f36597a3f6d616b0c8bd25cd611299bf353ec5ee2ae102e97694885c2f1"),
    ("libidn2-2.3.8-r0.apk", "d02ffda4510652f89c5fb89cd2e7ff721afb0c74e7d75476ad60bebe7ac0ae20"),
    ("libpsl-0.21.5-r3.apk", "b31e91371425d5f80c1db5cba2a849956b65c802add0b49de844b2ca961aa8da"),
    ("libunistring-1.4.2-r0.apk", "58abfcbce2459071c505771a572a79953d6043d72b643ed0d5285ca39cdaf85c"),
    ("nghttp2-libs-1.70.0-r0.apk", "7ef451f4dcdc065aa872c2f3c78b9d9bb4348caa5bcc70dee0c9e1fcf8e4c1fd"),
    ("zstd-libs-1.6.0-r1.apk", "923a9b5fffbc8272ce65b67fa7f768a9e3ea55c395b36030dc11635f29645eae"),
];

fn setup(k: &mut Kernel) {
    let cache = sys::cache::open(purebin::host_cache!());
    // One network: the downloads' and git-remote-https' connections.
    let net = Net::new();
    let downloads = sys::download::Downloads::new(k, cache, net, purebin::host_entropy!());
    downloads.allow(purebin::outbound!("dl-cdn.alpinelinux.org", 443));
    let pkg = |(file, sha): (&'static str, &str)| downloads.archive(leak(format!("{ALPINE}/{file}")), sha);
    let (git, musl, certs, busybox) = (pkg(GIT), pkg(MUSL), pkg(CA_CERTS), pkg(BUSYBOX));
    let libs: alloc::vec::Vec<_> = LIBS.iter().map(|&p| pkg(p)).collect();

    // The files every process sees: the loader's search path, the
    // libraries, the CA bundle, git's configuration, the clone.
    let root = Ram::new();
    let mut path = alloc::string::String::from("/lib\n");
    for i in 0..LIBS.len() {
        path += &format!("/pkg/{i}\n");
    }
    root.file("/etc/ld-musl-aarch64.path", leak(path).as_bytes());
    // An identity (the reflog names one; else git guesses it from
    // /etc/passwd and a DNS lookup of the host name), no maintenance.
    root.file("/root/.gitconfig", b"[user]\n\tname = Ada\n\temail = ada@example.com\n[init]\n\ttemplateDir =\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n");
    root.dir("/tmp");
    // Where git and the shell look for the programs they start (they run
    // only what they find there, executable): entries, not the binaries.
    // git's exec path is the package's (its scripts are read from there).
    root.program("/usr/bin/git");
    for applet in APPLETS {
        root.program(leak(format!("/bin/{applet}")));
    }
    let trees: &'static [&'static dyn sys::fs::FileSystem] = alloc::boxed::Box::leak(libs.iter().map(|l| l.tree("usr/lib")).collect::<alloc::vec::Vec<_>>().into_boxed_slice());
    let (lib, ssl, git_core) = (musl.tree("lib"), certs.tree("etc/ssl/certs"), git.tree("usr/libexec/git-core"));
    let files_for = move |fds: &'static Fds| {
        let files = Files::new(fds, root);
        files.mount("/dev", sys::fs::Dev::new());
        files.mount("/lib", lib);
        files.mount("/usr/libexec/git-core", git_core);
        files.mount("/etc/ssl/certs", ssl);
        for (i, t) in trees.iter().enumerate() {
            files.mount(leak(format!("/pkg/{i}")), *t);
        }
        files
    };

    let github = purebin::outbound!("github.com", 443);
    net.want_outbound(github); // resolved at boot: /etc/hosts
    let entropy = purebin::host_entropy!();
    let procs = sys::spawn::Processes::new();

    // git-remote-https: HTTPS to GitHub (only), its pipes to git.
    let remote = procs.template(k, "git-remote-https", b"", move |p, fds| {
        let files = files_for(fds);
        let sockets = Sockets::new(net, fds);
        sockets.allow_outbound(github);
        let entropy = sys::random::Entropy::open(entropy);
        let poll = sys::poll::Poll::new(fds);
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            BRK             => sys::mem::brk,
            MMAP            => fds.mmap(),
            MUNMAP          => sys::mem::munmap,
            MPROTECT        => sys::ignore,
            MADVISE         => sys::ignore,
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            CLOCK_GETTIME   => sys::time::clock_gettime_host, // certificate dates
            GETRANDOM       => entropy.getrandom(),           // TLS keys
            GETPID          => sys::process::getpid,
            GETEUID         => sys::process::getuid_root,
            GETUID          => sys::process::getuid_root,
            GETGID          => sys::process::getuid_root,
            GETEGID         => sys::process::getuid_root,
            UNAME           => sys::process::uname,
            IOCTL           => sys::console::ioctl_not_a_tty,
            OPENAT          => files.openat(),
            NEWFSTATAT      => files.newfstatat(),
            FACCESSAT       => files.faccessat(),
            GETCWD          => files.getcwd(),
            CHDIR           => files.chdir(),
            READ            => fds.read(),
            READV           => fds.readv(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            LSEEK           => fds.lseek(),
            FCNTL           => fds.fcntl(),
            FSTAT           => fds.fstat(),
            CLOSE           => fds.close(),
            SHUTDOWN        => sockets.shutdown(),
            SOCKET          => sockets.socket(),
            CONNECT         => sockets.connect(),
            SENDTO          => sockets.sendto(),
            RECVFROM        => sockets.recvfrom(),
            SETSOCKOPT      => sockets.setsockopt(),
            GETSOCKOPT      => sockets.getsockopt(),
            GETSOCKNAME     => sockets.getsockname(),
            GETPEERNAME     => sockets.getpeername(),
            PPOLL           => poll.ppoll(),
            PSELECT6        => poll.pselect6(),
            EVENTFD2        => poll.eventfd2(),
            EPOLL_CREATE1   => poll.epoll_create1(),
            EPOLL_CTL       => poll.epoll_ctl(),
            EPOLL_PWAIT     => poll.epoll_pwait(),
            CLONE           => sys::thread::clone, // threads only
            FUTEX           => sys::thread::futex,
            EXIT            => sys::thread::exit_thread,
            GETTID          => sys::thread::gettid,
            EXIT_GROUP      => sys::process::exit,
        });
    });

    // git: its files and the programs it starts; no network.
    let git_p = procs.program_later(k, &["git", "clone", "--depth", "1", URL, "/repo"], move |p, fds| {
        let files = files_for(fds);
        let pipes = sys::pipe::Pipes::new(fds);
        let poll = sys::poll::Poll::new(fds);
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            BRK             => sys::mem::brk,
            MMAP            => fds.mmap(),
            MUNMAP          => sys::mem::munmap,
            MPROTECT        => sys::ignore,
            MADVISE         => sys::ignore,
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            CLOCK_GETTIME   => sys::time::clock_gettime,
            GETRANDOM       => sys::random::getrandom_deterministic,
            GETPID          => sys::process::getpid,
            GETEUID         => sys::process::getuid_root,
            GETUID          => sys::process::getuid_root,
            IOCTL           => sys::console::ioctl_not_a_tty,
            OPENAT          => files.openat(),
            NEWFSTATAT      => files.newfstatat(),
            FACCESSAT       => files.faccessat(),
            MKDIRAT         => files.mkdirat(),
            UNLINKAT        => files.unlinkat(),
            RENAMEAT        => files.renameat(),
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
            PIPE2           => pipes.pipe2(),
            PPOLL           => poll.ppoll(),
            UNAME           => sys::process::uname,
            GETGID          => sys::process::getuid_root,
            GETEGID         => sys::process::getuid_root,
            GETPPID         => procs.getppid(),
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            SYSINFO         => sys::process::sysinfo,
            PRLIMIT64       => sys::process::prlimit64,
            FUTEX           => sys::thread::futex,
            EXIT            => sys::thread::exit_thread,
            GETTID          => sys::thread::gettid,
            FSYNC           => sys::ignore,
            FTRUNCATE       => fds.ftruncate(),
            MREMAP          => sys::mem::mremap_copy,
            MEMBARRIER      => sys::ignore, // one CPU: every barrier holds already
            SETITIMER       => sys::ignore, // the progress display's timer (no signals: never fires)
            CLONE           => procs.clone(), // threads too
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            EXIT_GROUP      => sys::process::exit,
        });
    });
    // Fixed dates: the same commit ids every run.
    git_p.env(&["HOME=/root", "PATH=/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM=1", "GIT_AUTHOR_DATE=2026-01-01T12:00:00Z", "GIT_COMMITTER_DATE=2026-01-01T12:00:00Z"]);

    // busybox: `sh` (git runs commands, hooks and its shell scripts with
    // it) and the applets scripts use, each by name (argv[0]).
    let sh = procs.template(k, "sh", b"", move |p, fds| {
        let files = files_for(fds);
        let pipes = sys::pipe::Pipes::new(fds);
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            BRK             => sys::mem::brk,
            MMAP            => fds.mmap(),
            MUNMAP          => sys::mem::munmap,
            MPROTECT        => sys::ignore,
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            CLOCK_GETTIME   => sys::time::clock_gettime,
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
            FACCESSAT       => files.faccessat(),
            MKDIRAT         => files.mkdirat(),
            UNLINKAT        => files.unlinkat(),
            RENAMEAT        => files.renameat(),
            READLINKAT      => files.readlinkat(),
            GETCWD          => files.getcwd(),
            CHDIR           => files.chdir(),
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            LSEEK           => fds.lseek(),
            FCNTL           => fds.fcntl(),
            FSTAT           => fds.fstat(),
            GETDENTS64      => fds.getdents64(),
            CLOSE           => fds.close(),
            DUP3            => fds.dup3(),
            PIPE2           => pipes.pipe2(),
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            EXIT_GROUP      => sys::process::exit,
        });
    });
    // git's message helper for its scripts (a program of its own).
    let envsubst = procs.template(k, "git-sh-i18n--envsubst", b"", move |p, fds| {
        let files = files_for(fds); // its libraries
        purebin::syscalls!(p, {
            OPENAT          => files.openat(),
            NEWFSTATAT      => files.newfstatat(),
            FACCESSAT       => files.faccessat(),
            READLINKAT      => files.readlinkat(),
            GETCWD          => files.getcwd(),
            CHDIR           => files.chdir(),
            GETDENTS64      => fds.getdents64(),
            PREAD64         => fds.pread64(),
            GETUID          => sys::process::getuid_root,
            GETEUID         => sys::process::getuid_root,
            UNAME           => sys::process::uname,
            FSTAT           => fds.fstat(),
            LSEEK           => fds.lseek(),
            FCNTL           => fds.fcntl(),
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            CLOCK_GETTIME   => sys::time::clock_gettime,
            GETPID          => sys::process::getpid,
            SET_TID_ADDRESS => sys::process::set_tid_address,
            BRK             => sys::mem::brk,
            MMAP            => fds.mmap(),
            MUNMAP          => sys::mem::munmap,
            MPROTECT        => sys::ignore,
            IOCTL           => sys::console::ioctl_not_a_tty,
            READ            => fds.read(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            EXIT_GROUP      => sys::process::exit,
        });
    });
    git.binary_for(git_p, "usr/bin/git")
        .binary_for_template(remote, "usr/libexec/git-core/git-remote-http")
        .binary_for_template(envsubst, "usr/libexec/git-core/git-sh-i18n--envsubst");
    busybox.binary_for_template(sh, "bin/busybox");
    let git_t = git_p.template();
    // Who may start what: git and the shell start git, its scripts (with
    // the shell), the shell and busybox's applets; only git starts the
    // HTTPS helper.
    let decide = move |e: &sys::spawn::Exec| match e.path() {
        "/usr/libexec/git-core/git-remote-https" => e.run(remote),
        "/usr/libexec/git-core/git-sh-i18n--envsubst" => e.run(envsubst),
        "/usr/bin/git" => e.run(git_t),
        p if p.starts_with("/usr/libexec/git-core/") && SCRIPTS.contains(&e.name()) => e.script(sh, "sh"),
        _ if e.full_path().starts_with("/repo/.git/hooks/") => e.script(sh, "sh"), // hooks are shell scripts here
        p if p.starts_with("/usr/libexec/git-core/git") => e.run(git_t), // git and its dashed commands
        p if p.strip_prefix("/bin/").is_some_and(|a| APPLETS.contains(&a)) => e.run(sh),
        _ => e.refuse(Errno::ENOENT),
    };
    procs.on_exec(git_t, decide);
    procs.on_exec(sh, move |e| match e.path() {
        "/usr/libexec/git-core/git-remote-https" => e.refuse(Errno::EACCES), // git's helper, not the shell's
        _ => decide(e),
    });

    git_p.start_after(musl).start_after(certs).start_after(busybox);
    for l in &libs {
        git_p.start_after(*l);
    }
    let show: &'static Show = alloc::boxed::Box::leak(alloc::boxed::Box::new(Show { git: git_p, root, net, waiting: core::cell::RefCell::default(), step: core::cell::Cell::new(0) }));
    purebin::register_subsystem(show);
    git_p.start_after(show);
}

/// git's commands that are shell scripts (in its exec path).
const SCRIPTS: &[&str] = &[
    "git-submodule", "git-merge-octopus", "git-merge-one-file", "git-merge-resolve", "git-mergetool",
    "git-quiltimport", "git-request-pull", "git-web--browse", "git-difftool--helper", "git-filter-branch",
];

/// busybox's applets on `PATH` (`/bin`): the shell and what git's scripts use.
const APPLETS: &[&str] = &[
    "sh", "cat", "sed", "grep", "tr", "cut", "sort", "uniq", "wc", "head", "tail", "basename", "dirname", "mkdir",
    "rm", "mv", "cp", "ls", "env", "expr", "true", "false", "printf", "echo", "test", "[", "uname",
];

fn leak(s: alloc::string::String) -> &'static str {
    alloc::boxed::Box::leak(s.into_boxed_str())
}

/// Starts git once GitHub's address is known (`/etc/hosts`); prints the
/// clone once git exited.
struct Show {
    git: &'static Program,
    root: &'static Ram,
    net: &'static Net,
    waiting: core::cell::RefCell<alloc::vec::Vec<&'static Program>>,
    /// The command running: 0 the clone, then `STEPS[n - 1]`.
    step: core::cell::Cell<usize>,
}

/// Everyday commands after the clone (a survey: each one's exit status).
const STEPS: &[&[&str]] = &[
    &["git", "-C", "/repo", "log", "--oneline", "-1"],
    &["git", "-C", "/repo", "status", "--short", "--branch"],
    &["git", "-C", "/repo", "describe", "--always"],
    &["git", "-C", "/repo", "checkout", "-q", "-b", "work"],
    &["git", "-C", "/repo", "commit", "-q", "--allow-empty", "-m", "Empty commit"], // runs the post-commit hook
    &["git", "-C", "/repo", "config", "alias.hello", "!echo hello from an alias in $(pwd)"],
    &["git", "-C", "/repo", "hello"],
    &["git", "-C", "/repo", "fsck", "--no-progress"],
    &["git", "-C", "/repo", "gc", "-q"],
    &["git", "-C", "/repo", "maintenance", "run"],
    &["git", "-C", "/repo", "submodule", "status"],
    &["git", "clone", "-q", "/repo", "/copy"],
    &["git", "-C", "/copy", "log", "--oneline"],
    &["git", "-C", "/repo", "fetch", "-q", "--depth", "1", "origin"],
];

impl StartSignal for Show {
    fn add_waiting(&self, program: &'static Program) {
        self.waiting.borrow_mut().push(program);
    }
    fn ready(&self) -> bool {
        self.hosts_written()
    }
}

impl Show {
    /// Writes `/etc/hosts` once the names resolved; true then.
    fn hosts_written(&self) -> bool {
        if !self.net.outbound_resolved() {
            return false;
        }
        if self.root.lookup(b"etc/hosts").is_err() {
            self.root.file("/etc/hosts", leak(alloc::string::String::from_utf8(self.net.hosts_file()).unwrap_or_default()).as_bytes());
        }
        true
    }
}

impl Subsystem for Show {
    fn keeps_alive(&self) -> bool {
        !self.waiting.borrow().is_empty()
    }

    fn idle(&self) -> bool {
        if !self.waiting.borrow().is_empty() {
            if !self.hosts_written() {
                return false;
            }
            for p in self.waiting.take() {
                p.start();
            }
            return true;
        }
        let Some(status) = self.git.exit_status() else { return false };
        let n = self.step.get();
        if n == 0 {
            println!("git clone exited with {status}");
            let show = |path: &str| {
                let node = self.root.lookup(path.as_bytes()).ok();
                let data = node.and_then(|n| self.root.contents(n)).unwrap_or(b"(missing)\n");
                println!("{path}: {}", core::str::from_utf8(data).unwrap_or("?").trim_end());
            };
            show("repo/.git/HEAD");
            show("repo/.git/shallow");
            show("repo/README");
            // A hook (git runs it with the shell: see the exec handler).
            self.root.executable("/repo/.git/hooks/post-commit", b"#!/bin/sh\necho \"post-commit hook: $(git log -1 --format=%s)\" > /tmp/hook.txt\n");
        } else {
            if let Ok(node) = self.root.lookup(b"tmp/hook.txt") {
                print!("{}", core::str::from_utf8(self.root.contents(node).unwrap_or(b"")).unwrap_or("?"));
                let _ = self.root.unlink(b"tmp/hook.txt");
            }
            println!("-> exit {status}");
        }
        if n == STEPS.len() {
            purebin::exit(0);
        }
        println!("$ {}", STEPS[n].join(" "));
        self.step.set(n + 1);
        self.git.set_argv(STEPS[n]);
        self.git.restart();
        true
    }
}
