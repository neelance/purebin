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
use alloc::vec::Vec;
use core::cell::Cell;

use purebin::exit_code::ExitCode;
use purebin::kernel::Node;
use purebin::syscall::Errno;
use purebin::{Kernel, Program, print, println};
use purebin_net::{Net, Sockets};
use purebin_posix as sys;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::run::{In, Run, Tool};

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
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let nix = downloads.nix();
    let (git, bash, coreutils, sed, grep, cacert) = (nix.closure(GIT), nix.closure(BASH), nix.closure(COREUTILS), nix.closure(SED), nix.closure(GREP), nix.closure(CACERT));
    let gettext = nix.closure(GETTEXT);

    // The files every process sees: the store (binaries name their
    // loader, libraries and tools there), git's configuration, the
    // repositories. Each command writes in a layer of its own.
    let root = Tree::empty();
    // An identity (the reflog names one; else git guesses it from
    // /etc/passwd and a DNS lookup of the host name), no automatic
    // maintenance, hooks from /hooks.
    let root = root.file("/root/.gitconfig", b"[user]\n\tname = Ada\n\temail = ada@example.com\n[init]\n\ttemplateDir =\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n[core]\n\thooksPath = /hooks\n");
    // A hook (git runs it with the shell: see the exec handler).
    let root = root.executable("/hooks/post-commit", b"#!/bin/sh\necho \"post-commit hook: $(git log -1 --format=%s)\" > /tmp/hook.txt\n");
    let root = root.dir("/tmp");
    let root = root.file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
    let store = nix.store_of(&[git, bash, coreutils, sed, grep, cacert, gettext]); // git starts once all are here
    // The root with /etc/hosts: git starts once GitHub's address is known.
    let root: &'static Tree = alloc::boxed::Box::leak(alloc::boxed::Box::new(root)); // the exec handler reads it
    let root_var = net.with_hosts(root.clone());

    let github = purebin_net::outbound!("github.com", 443);
    net.want_outbound(github); // resolved at boot: /etc/hosts
    let entropy = purebin_posix::host_entropy!();
    let procs = sys::spawn::Processes::new();
    // The files of the command going on (one at a time), which the
    // processes git starts share.
    let files_now: &'static Cell<Option<&'static Files>> = alloc::boxed::Box::leak(alloc::boxed::Box::new(Cell::new(None)));
    let files_of = move |fds: &'static Fds| files_now.get().expect("a git command").share(fds);

    // What every program here gets: git's own base (memory, its files,
    // descriptors, ids: purebin_git::syscalls), and what bash and the
    // tools ask for besides.
    let common = move |p: &'static Program, fds: &'static Fds, files: &'static Files| {
        purebin_git::syscalls::common(p, fds, files, procs);
        purebin::syscalls!(p, {
            GETRESUID       => sys::process::getresuid_root,
            GETRESGID       => sys::process::getresuid_root,
            UMASK           => sys::process::umask,
            GETPGID         => sys::process::getpgid_own,
            SETPGID         => sys::process::setpgid_ignore,
            GETRUSAGE       => sys::process::getrusage,
            SIGALTSTACK     => sys::signal::sigaltstack_ignore,
            PRCTL           => sys::ignore, // a process's name (coreutils)
        });
    };
    // The deterministic clock and randomness (temporary file names), for
    // the tools.
    let local = move |p: &'static Program| {
        purebin::syscalls!(p, {
            SOCKET          => sys::unavailable, // glibc asks nscd first, then reads /etc/passwd
            CLOCK_GETTIME   => sys::time::clock_gettime,
            GETTIMEOFDAY    => sys::time::gettimeofday,
            GETRANDOM       => sys::random::getrandom_deterministic,
        });
    };

    // git-remote-https: HTTPS to GitHub (only).
    let remote = procs.template_at(k, "git-remote-https", git.file("libexec/git-core/git-remote-http"), move |p, fds| {
        common(p, fds, files_of(fds));
        let sockets = Sockets::new(net, fds);
        sockets.allow_outbound(github);
        purebin_git::syscalls::remote(p, fds, sockets, entropy);
    });
    // git's message helper for its scripts, and the tools the scripts
    // name: no network, no processes of their own.
    let tool = move |p: &'static Program, fds: &'static Fds| {
        common(p, fds, files_of(fds));
        local(p);
    };
    let envsubst = procs.template_at(k, "git-sh-i18n--envsubst", git.file("libexec/git-core/git-sh-i18n--envsubst"), tool);
    let coreutils_t = procs.template_at(k, "coreutils", coreutils.file("bin/coreutils"), tool);
    let sed_t = procs.template_at(k, "sed", sed.file("bin/sed"), tool);
    let grep_t = procs.template_at(k, "grep", grep.file("bin/grep"), tool);
    let gettext_t = procs.template_at(k, "gettext", gettext.file("bin/gettext"), tool);
    let gettext_envsubst = procs.template_at(k, "envsubst", gettext.file("bin/envsubst"), tool);
    // bash: git runs aliases, hooks, its scripts and the local transport
    // with it.
    let sh = procs.template_at(k, "sh", bash.file("bin/bash"), move |p, fds| {
        common(p, fds, files_of(fds));
        purebin_git::syscalls::git(p, fds, procs); // as git: the clock, fork/exec
    });

    // git, a tool: each command a run on the root, the store and the
    // repositories as the last command left them; no network of its
    // own. What a run leaves is the repositories, whole (the next
    // command's input), and the hook's note.
    let git_tool = Tool::at(k, "git", git.file("bin/git"), &["/", "/nix/store", "/repo", "/copy"], move |p, fds, files| {
        files.mount("/dev", sys::fs::Dev::new());
        files_now.set(Some(files));
        procs.started(p, fds);
        common(p, fds, files);
        purebin_git::syscalls::git(p, fds, procs);
    });
    let hook_note = sys::fs::written_under(&["/tmp/hook.txt"]);
    let repos = sys::fs::under(&["/repo", "/copy"]);
    git_tool.keep(move |path, e| repos(path, e) || hook_note(path, e));
    // Fixed dates: the same commit ids every run. The CA bundle for curl.
    // git's scripts expect coreutils, sed and grep on PATH (as on any system).
    let path = leak(format!("PATH={COREUTILS}/bin:{SED}/bin:{GREP}/bin"));
    let env = alloc::vec!["HOME=/root", path, "GIT_CONFIG_NOSYSTEM=1", "GIT_AUTHOR_DATE=2026-01-01T12:00:00Z", "GIT_COMMITTER_DATE=2026-01-01T12:00:00Z", leak(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt"))];
    git_tool.env(alloc::boxed::Box::leak(env.into_boxed_slice()));
    let git_t = git_tool.template();
    // Its processes' children (until they exec): git again.
    procs.adopt(git_t, move |p, fds| {
        common(p, fds, files_of(fds));
        purebin_git::syscalls::git(p, fds, procs);
    });

    // Who may start what, by store path: git's commands, its helpers, the
    // shell and the tools its scripts name. A script runs with bash when
    // its #! line names bash or /bin/sh. Only git starts the HTTPS helper.
    let git_core = leak(format!("{GIT}/libexec/git-core/"));
    let contents = move |path: &str| -> Option<purebin::Bytes> {
        match path.strip_prefix("/nix/store/") {
            Some(rel) => store.tree().read(rel),
            None => root.read(path),
        }
    };
    let bash_sh = leak(format!("{BASH}/bin/sh"));
    let decide = move |e: &sys::spawn::Exec| {
        let p = e.full_path();
        if let Some(interp) = e.interpreter(contents) {
            return if interp == bash_sh || interp == "/bin/sh" { e.script(sh, &interp) } else { e.refuse(Errno::ENOENT) };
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

    // The commands, a chain of runs: each one's repositories are the
    // last one's output (the clone starts from empty ones). A command
    // that fails stops the chain: the next waits for an output that
    // never comes.
    let empty: &'static dyn sys::fs::Var = Tree::empty().var();
    let mut runs: Vec<&'static Run> = Vec::new();
    for argv in core::iter::once(CLONE).chain(STEPS.iter().copied()) {
        let (repo, copy): (In, In) = match runs.last() {
            None => (empty.into(), empty.into()),
            Some(last) => (last.output().at("/repo").into(), last.output().at("/copy").into()),
        };
        runs.push(git_tool.run(argv, &[root_var.into(), store.into(), repo, copy]));
    }
    // The output: each command's status, observed one after another (the
    // next is needed only once the last one is reported).
    let current: &'static Current = alloc::boxed::Box::leak(alloc::boxed::Box::new(Current { runs, at: Cell::new(0) }));
    k.exit_code(purebin_timeline::steps(current, STEPS.len() + 1, move |n, status| current.report(n, status)));
}

fn leak(s: alloc::string::String) -> &'static str {
    alloc::boxed::Box::leak(s.into_boxed_str())
}

/// The clone: the first command.
const CLONE: &[&str] = &["git", "clone", "--depth", "1", URL, "/repo"];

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

/// The command being observed, one after another: its run's status.
struct Current {
    runs: Vec<&'static Run>,
    at: Cell<usize>,
}

impl Current {
    /// Command `n` ended with `status`: report, then go on to the next.
    fn report(&self, n: usize, status: u32) {
        let out = self.runs[n].outcome().map(|(_, tree)| tree).unwrap_or_else(Tree::empty);
        if n == 0 {
            println!("git clone exited with {status}");
            for path in [".git/HEAD", ".git/shallow", "README"] {
                let data = out.read(&format!("/repo/{path}"));
                let data = data.as_deref().unwrap_or(b"(missing)\n");
                println!("repo/{path}: {}", core::str::from_utf8(data).unwrap_or("?").trim_end());
            }
        } else {
            // What the hook wrote.
            if let Some(hook) = out.read("/tmp/hook.txt") {
                print!("{}", core::str::from_utf8(&hook).unwrap_or("?"));
            }
            println!("-> exit {status}");
        }
        if let Some(next) = STEPS.get(n) {
            println!("$ {}", next.join(" "));
            self.at.set(n + 1);
        }
    }
}

impl Node for Current {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.runs[self.at.get()]);
    }
}

impl ExitCode for Current {
    fn status(&self) -> Option<u32> {
        self.runs[self.at.get()].status()
    }
}
