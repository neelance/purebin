//! Kernel for git (nixpkgs' gitMinimal): `git clone --depth 1` of a
//! GitHub repository over HTTPS, then everyday commands in the clone
//! (commit with a hook, an alias, fsck, gc, maintenance, submodule, a
//! local clone, fetch). git starts other programs with fork and exec
//! (`sys::spawn`): git itself, its HTTPS helper, its shell scripts (bash)
//! and the tools they name (coreutils, sed, grep). What each exec runs is
//! decided here, by store path; only the HTTPS helper may reach the
//! network. Everything comes from the Nix binary cache (`purebin_fetch::nix`): one
//! store path pinned, its closure checked and cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;

use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Output, Publish, Ram};
use purebin_net::{Net, Sockets};
use purebin::syscall::Errno;
use purebin::{Kernel, Program, StartSignal, Subsystem, print, println};
use purebin_posix as sys;

purebin::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

/// nixpkgs' gitMinimal 2.56.0 for aarch64-linux (Hydra build 352370942).
const GIT: &str = "/nix/store/lq3vw8dbnfxql6crlx2jfinppdpgz9j6-git-minimal-2.56.0";
/// In git's closure: the shell and tools its scripts name by store path.
const BASH: &str = "/nix/store/xl3n26zm1kv1zhj3mma2x929f4sx3dlh-bash-5.3p20";
const COREUTILS: &str = "/nix/store/jw0lpdmxdr8ixp4a0hmjpvdg4r6y7p35-coreutils-9.12";
const SED: &str = "/nix/store/5yv04945c9sx22h47ckz4vl3jkjqnmcb-gnused-4.10";
const GREP: &str = "/nix/store/7dwc9h9kw4d3q2536h9yrwpaknx8rbfb-gnugrep-3.12";
const GETTEXT: &str = "/nix/store/3dgwmrm76gg1l53n4axckf990q2n0fqk-gettext-1.0";
/// Mozilla's CA bundle (nixpkgs' cacert 3.131.1, build 352353988).
const CACERT: &str = "/nix/store/j21c6l74ch4fdzpl25lsywm0wy95s9gr-nss-cacert-3.131.1";

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    // One network: the downloads' and git-remote-https' connections.
    let net = Net::new();
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
    downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
    let nix = purebin_fetch::nix::Nix::new(downloads);
    let (git, bash, coreutils, sed, grep, cacert) = (nix.closure(GIT), nix.closure(BASH), nix.closure(COREUTILS), nix.closure(SED), nix.closure(GREP), nix.closure(CACERT));
    let gettext = nix.closure(GETTEXT);

    // The files every process sees: the store (binaries name their
    // loader, libraries and tools there), git's configuration, the
    // repositories. The root starts fresh at each command.
    let root = Ram::new();
    // An identity (the reflog names one; else git guesses it from
    // /etc/passwd and a DNS lookup of the host name), no automatic
    // maintenance, hooks from /hooks.
    root.file("/root/.gitconfig", b"[user]\n\tname = Ada\n\temail = ada@example.com\n[init]\n\ttemplateDir =\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n[core]\n\thooksPath = /hooks\n");
    // A hook (git runs it with the shell: see the exec handler).
    root.executable("/hooks/post-commit", b"#!/bin/sh\necho \"post-commit hook: $(git log -1 --format=%s)\" > /tmp/hook.txt\n");
    root.dir("/tmp");
    root.file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
    let store = nix.store();
    // The repositories: what each command leaves is the next one's
    // input. A command's tree starts as a copy of the last good one and
    // is published when git exits with 0 (the clone starts empty).
    let (repo, copy) = (Output::new_later(Publish::Exit), Output::new_later(Publish::Exit));
    repo.start_from(repo);
    copy.start_from(copy);
    let files_for = move |fds: &'static Fds| {
        let files = Files::new(fds, root);
        files.mount("/dev", sys::fs::Dev::new());
        files.mount("/nix/store", store);
        files.mount("/repo", repo.writer());
        files.mount("/copy", copy.writer());
        files
    };

    let github = purebin_net::outbound!("github.com", 443);
    net.want_outbound(github); // resolved at boot: /etc/hosts
    let entropy = purebin_posix::host_entropy!();
    let procs = sys::spawn::Processes::new();

    // What every program here gets: memory, its files (read and write),
    // descriptors, ids, the deterministic clock.
    let common = move |p: &'static Program, fds: &'static Fds, files: &'static Files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            SET_ROBUST_LIST => sys::thread::set_robust_list,
            RSEQ            => sys::thread::rseq_unavailable,
            PRLIMIT64       => sys::process::prlimit64,
            BRK             => sys::mem::brk,
            MMAP            => fds.mmap(), // the loader maps the libraries
            MUNMAP          => sys::mem::munmap,
            MREMAP          => sys::mem::mremap_copy,
            MPROTECT        => sys::ignore,
            MADVISE         => sys::ignore,
            RT_SIGACTION    => sys::signal::rt_sigaction_ignore,
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            GETPID          => sys::process::getpid,
            GETPPID         => procs.getppid(),
            GETUID          => sys::process::getuid_root,
            GETEUID         => sys::process::getuid_root,
            GETGID          => sys::process::getuid_root,
            GETEGID         => sys::process::getuid_root,
            GETRESUID       => sys::process::getresuid_root,
            GETRESGID       => sys::process::getresuid_root,
            UMASK           => sys::process::umask,
            GETPGID         => sys::process::getpgid_own,
            SETPGID         => sys::process::setpgid_ignore,
            GETRUSAGE       => sys::process::getrusage,
            SIGALTSTACK     => sys::signal::sigaltstack_ignore,
            PRCTL           => sys::ignore, // a process's name (coreutils)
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
            EXIT_GROUP      => sys::process::exit,
        });
    };
    // The deterministic clock and randomness (temporary file names), for
    // all but the HTTPS helper.
    let local = move |p: &'static Program| {
        purebin::syscalls!(p, {
            SOCKET          => sys::unavailable, // glibc asks nscd first, then reads /etc/passwd
            CLOCK_GETTIME   => sys::time::clock_gettime,
            GETTIMEOFDAY    => sys::time::gettimeofday,
            GETRANDOM       => sys::random::getrandom_deterministic,
        });
    };
    // Programs that start programs: pipes, fork/exec, waiting.
    let spawning = move |p: &'static Program, fds: &'static Fds| {
        let pipes = sys::pipe::Pipes::new(fds);
        let poll = sys::poll::Poll::new(fds);
        purebin::syscalls!(p, {
            PIPE2           => pipes.pipe2(),
            PPOLL           => poll.ppoll(),
            PSELECT6        => poll.pselect6(),
            CLONE           => procs.clone(), // threads too
            CLONE3          => sys::unavailable, // glibc then uses clone
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
            FUTEX           => sys::thread::futex,
            EXIT            => sys::thread::exit_thread,
            GETTID          => sys::thread::gettid,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            SYSINFO         => sys::process::sysinfo,
            MEMBARRIER      => sys::ignore, // one CPU: every barrier holds already
            SETITIMER       => sys::ignore, // the progress display's timer (no signals: never fires)
        });
    };

    // git-remote-https: HTTPS to GitHub (only).
    let remote = procs.template(k, "git-remote-https", b"", move |p, fds| {
        let files = files_for(fds);
        common(p, fds, files);
        let sockets = Sockets::new(net, fds);
        sockets.allow_outbound(github);
        let entropy = sys::random::Entropy::open(entropy);
        let poll = sys::poll::Poll::new(fds);
        purebin::syscalls!(p, {
            CLOCK_GETTIME   => sys::time::clock_gettime_host, // certificate dates
            GETTIMEOFDAY    => sys::time::gettimeofday_host,
            GETRANDOM       => entropy.getrandom(),           // TLS keys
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
            CLONE           => sys::thread::clone, // threads only
            CLONE3          => sys::thread::clone3,
            FUTEX           => sys::thread::futex,
            EXIT            => sys::thread::exit_thread,
            GETTID          => sys::thread::gettid,
        });
        poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    });
    // git's message helper for its scripts, and the tools the scripts
    // name: no network, no processes of their own.
    let tool = move |p: &'static Program, fds: &'static Fds| {
        common(p, fds, files_for(fds));
        local(p);
    };
    let envsubst = procs.template(k, "git-sh-i18n--envsubst", b"", tool);
    let coreutils_t = procs.template(k, "coreutils", b"", tool);
    let sed_t = procs.template(k, "sed", b"", tool);
    let grep_t = procs.template(k, "grep", b"", tool);
    let gettext_t = procs.template(k, "gettext", b"", tool);
    let gettext_envsubst = procs.template(k, "envsubst", b"", tool);
    // bash: git runs aliases, hooks, its scripts and the local transport
    // with it.
    let sh = procs.template(k, "sh", b"", move |p, fds| {
        common(p, fds, files_for(fds));
        local(p);
        spawning(p, fds);
    });

    // git: its files and the programs it starts; no network.
    let git_p = procs.program_later(k, &["git", "clone", "--depth", "1", URL, "/repo"], move |p, fds| {
        common(p, fds, files_for(fds));
        local(p);
        spawning(p, fds);
    });
    // Fixed dates: the same commit ids every run. The CA bundle for curl.
    // git's scripts expect coreutils, sed and grep on PATH (as on any system).
    let path = leak(format!("PATH={COREUTILS}/bin:{SED}/bin:{GREP}/bin"));
    let env = alloc::vec!["HOME=/root", path, "GIT_CONFIG_NOSYSTEM=1", "GIT_AUTHOR_DATE=2026-01-01T12:00:00Z", "GIT_COMMITTER_DATE=2026-01-01T12:00:00Z", leak(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt"))];
    git_p.env(alloc::boxed::Box::leak(env.into_boxed_slice()));
    repo.produced_by(git_p);
    copy.produced_by(git_p);
    git.binary_for(git_p, "bin/git")
        .binary_for_template(remote, "libexec/git-core/git-remote-http")
        .binary_for_template(envsubst, "libexec/git-core/git-sh-i18n--envsubst");
    bash.binary_for_template(sh, "bin/bash");
    coreutils.binary_for_template(coreutils_t, "bin/coreutils");
    sed.binary_for_template(sed_t, "bin/sed");
    grep.binary_for_template(grep_t, "bin/grep");
    gettext.binary_for_template(gettext_t, "bin/gettext").binary_for_template(gettext_envsubst, "bin/envsubst");
    let git_t = git_p.template();

    // Who may start what, by store path: git's commands, its helpers, the
    // shell and the tools its scripts name. A script runs with bash when
    // its #! line names bash or /bin/sh. Only git starts the HTTPS helper.
    let git_core = leak(format!("{GIT}/libexec/git-core/"));
    let contents = move |path: &str| -> Option<&'static [u8]> {
        let (fs, rel): (&dyn FileSystem, &str) = match path.strip_prefix("/nix/store/") {
            Some(rel) => (store, rel),
            None => (root, path.strip_prefix('/')?),
        };
        fs.lookup(rel.as_bytes()).ok().and_then(|n| fs.contents(n))
    };
    let bash_sh = leak(format!("{BASH}/bin/sh"));
    let decide = move |e: &sys::spawn::Exec| {
        let p = e.full_path();
        if let Some(interp) = e.interpreter(contents) {
            return if interp == bash_sh || interp == "/bin/sh" { e.script(sh, interp) } else { e.refuse(Errno::ENOENT) };
        }
        match p {
            _ if p == format!("{git_core}git-remote-https") => e.run(remote),
            _ if p == format!("{git_core}git-sh-i18n--envsubst") => e.run(envsubst),
            _ if p.starts_with(git_core) || p == format!("{GIT}/bin/git") => e.run(git_t), // git and its commands (links to it)
            _ if p.starts_with(&format!("{BASH}/bin/")) => e.run(sh),
            _ if p.starts_with(&format!("{COREUTILS}/bin/")) => e.run(coreutils_t),
            _ if p == format!("{SED}/bin/sed") => e.run(sed_t),
            _ if p == format!("{GREP}/bin/grep") => e.run(grep_t),
            _ if p == format!("{GETTEXT}/bin/gettext") => e.run(gettext_t),
            _ if p == format!("{GETTEXT}/bin/envsubst") => e.run(gettext_envsubst),
            _ => e.refuse(Errno::ENOENT),
        }
    };
    procs.on_exec(git_t, decide);
    procs.on_exec(sh, move |e| match e.full_path() {
        p if p == format!("{git_core}git-remote-https") => e.refuse(Errno::EACCES), // git's helper, not the shell's
        _ => decide(e),
    });

    for c in [git, bash, coreutils, sed, grep, cacert, gettext] {
        git_p.start_after(c);
    }
    let show: &'static Show = alloc::boxed::Box::leak(alloc::boxed::Box::new(Show { git: git_p, root, repo, net, waiting: core::cell::RefCell::default(), step: core::cell::Cell::new(0) }));
    purebin::register_subsystem(show);
    git_p.start_after(show);
}

fn leak(s: alloc::string::String) -> &'static str {
    alloc::boxed::Box::leak(s.into_boxed_str())
}

/// Starts git once GitHub's address is known (`/etc/hosts`); prints the
/// clone once git exited.
struct Show {
    git: &'static Program,
    root: &'static Ram,
    /// The repository as the last command left it.
    repo: &'static Output,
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
            let repo = self.repo.reader();
            let show = |path: &str| {
                let node = repo.lookup(path.as_bytes()).ok();
                let data = node.and_then(|n| repo.contents(n)).unwrap_or(b"(missing)\n");
                println!("repo/{path}: {}", core::str::from_utf8(data).unwrap_or("?").trim_end());
            };
            show(".git/HEAD");
            show(".git/shallow");
            show("README");
        } else {
            // What the hook wrote (gone when git starts again: a fresh root).
            let ran = self.root.view(); // what the run wrote
            if let Ok(node) = ran.lookup(b"tmp/hook.txt") {
                print!("{}", core::str::from_utf8(ran.contents(node).unwrap_or(b"")).unwrap_or("?"));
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
