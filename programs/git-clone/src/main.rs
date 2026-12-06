//! Kernel for git (nixpkgs' gitMinimal): `git clone --depth 1` of a
//! GitHub repository over HTTPS, then everyday commands in the clone
//! (commit with a hook, an alias, fsck, gc, maintenance, submodule, a
//! local clone, fetch). git starts other programs with fork and exec
//! (`purebin_posix::spawn`): git itself, its HTTPS helper, its shell scripts (bash)
//! and the tools they name (coreutils, sed, grep). What each exec runs is
//! decided here, by store path; only the HTTPS helper may reach the
//! network. Everything comes from the Nix binary cache (`purebin_fetch::nix`): one
//! store path pinned, its closure checked and cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::vec::Vec;

use purebin_machine::exit_code::Job;
use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, Process, print, println};
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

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
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    // One network: the downloads' and git-remote-https' connections.
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let nix = downloads.nix();
    let (git, bash, coreutils, sed, grep, cacert) = (
        nix.closure(GIT),
        nix.closure(BASH),
        nix.closure(COREUTILS),
        nix.closure(SED),
        nix.closure(GREP),
        nix.closure(CACERT),
    );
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
    let root = root.file(
        "/hooks/post-commit",
        b"#!/bin/sh\necho \"post-commit hook: $(git log -1 --format=%s)\" > /hook.txt\n",
    );
    let root = root.dir("/tmp");
    let root = root.file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
    let store = nix.store_of(&[git, bash, coreutils, sed, grep, cacert, gettext]); // git starts once all are here
    // The root with /etc/hosts: git starts once GitHub's address is known.
    let root: &'static Tree = alloc::boxed::Box::leak(alloc::boxed::Box::new(root)); // the exec handler reads it
    let root_var = net.with_hosts(root.clone());

    let github = purebin_net::outbound!("github.com", 443);
    net.want_outbound(github); // resolved at boot: /etc/hosts
    let entropy = purebin_posix::host_entropy!();
    let procs = purebin_posix::spawn::Processes::new();

    // What every program here gets: git's own base (memory, its files,
    // descriptors, ids: purebin_git::syscalls), and what bash and the
    // tools ask for besides.
    let common = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        purebin_git::syscalls::common(p, fds, files, procs);
        purebin_machine::syscalls!(p, {
            GETRESUID       => purebin_posix::process::getresuid_root,
            GETRESGID       => purebin_posix::process::getresuid_root,
            UMASK           => purebin_posix::process::umask,
            GETPGID         => purebin_posix::process::getpgid_own,
            SETPGID         => purebin_posix::process::setpgid_ignore,
            GETRUSAGE       => purebin_posix::process::getrusage,
            SIGALTSTACK     => purebin_posix::signal::sigaltstack_ignore,
            PRCTL           => purebin_posix::ignore, // a process's name (coreutils)
        });
    };
    // The deterministic clock and randomness (temporary file names), for
    // the tools.
    let local = move |p: &'static Process| {
        purebin_machine::syscalls!(p, {
            SOCKET          => purebin_posix::unavailable, // glibc asks nscd first, then reads /etc/passwd
            CLOCK_GETTIME   => purebin_posix::time::clock_gettime,
            GETTIMEOFDAY    => purebin_posix::time::gettimeofday,
            GETRANDOM       => purebin_posix::random::getrandom_deterministic,
        });
    };

    // git-remote-https: HTTPS to GitHub (only).
    let remote = procs.program_at(
        k,
        "git-remote-https",
        git.file("libexec/git-core/git-remote-http"),
        move |p, fds, files| {
            common(p, fds, files);
            let sockets = Sockets::new(net, fds);
            sockets.allow_outbound(github);
            purebin_git::syscalls::remote(p, fds, sockets, entropy);
        },
    );
    // git's message helper for its scripts, and the tools the scripts
    // name: no network, no processes of their own.
    let tool = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        common(p, fds, files);
        local(p);
    };
    let envsubst = procs.program_at(
        k,
        "git-sh-i18n--envsubst",
        git.file("libexec/git-core/git-sh-i18n--envsubst"),
        tool,
    );
    let coreutils_t = procs.program_at(k, "coreutils", coreutils.file("bin/coreutils"), tool);
    let sed_t = procs.program_at(k, "sed", sed.file("bin/sed"), tool);
    let grep_t = procs.program_at(k, "grep", grep.file("bin/grep"), tool);
    let gettext_t = procs.program_at(k, "gettext", gettext.file("bin/gettext"), tool);
    let gettext_envsubst = procs.program_at(k, "envsubst", gettext.file("bin/envsubst"), tool);
    // bash: git runs aliases, hooks, its scripts and the local transport
    // with it.
    let sh = procs.program_at(k, "sh", bash.file("bin/bash"), move |p, fds, files| {
        common(p, fds, files);
        purebin_git::syscalls::git(p, fds, procs); // as git: the clock, fork/exec
    });

    // git, a tool: each command a run on the root, the store and the
    // repositories as the last command left them; no network of its
    // own. What a run leaves is what it wrote: in the repositories (the
    // next command's input has it over the last one's), the hook's note.
    let git_tool = Tool::new(
        k,
        git.file("bin/git"),
        &["/", "/nix/store", "/repo", "/copy", "/world"],
        move |p, fds, files| {
            files.mount("/dev", purebin_posix::fs::Dev::new());
            procs.started(p, fds, files);
            common(p, fds, files);
            purebin_git::syscalls::git(p, fds, procs);
        },
    );
    // Fixed dates: the same commit ids every run. The CA bundle for curl.
    // git's scripts expect coreutils, sed and grep on PATH (as on any system).
    let path = leak(format!("PATH={COREUTILS}/bin:{SED}/bin:{GREP}/bin"));
    let env = alloc::vec![
        "HOME=/root",
        path,
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_AUTHOR_DATE=2026-01-01T12:00:00Z",
        "GIT_COMMITTER_DATE=2026-01-01T12:00:00Z",
        leak(format!(
            "SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt"
        ))
    ];
    git_tool.env(alloc::boxed::Box::leak(env.into_boxed_slice()));
    let git_t = git_tool.program();
    // Its processes' children (until they exec): git again.
    procs.adopt(git_t, move |p, fds, files| {
        common(p, fds, files);
        purebin_git::syscalls::git(p, fds, procs);
    });

    // Who may start what, by store path: git's commands, its helpers, the
    // shell and the tools its scripts name. A script runs with bash when
    // its #! line names bash or /bin/sh. Only git starts the HTTPS helper.
    let git_core = leak(format!("{GIT}/libexec/git-core/"));
    let contents = move |path: &str| -> Option<purebin_machine::Bytes> {
        match path.strip_prefix("/nix/store/") {
            Some(rel) => store.tree().read(rel),
            None => root.read(path),
        }
    };
    let bash_sh = leak(format!("{BASH}/bin/sh"));
    let decide = move |e: &purebin_posix::spawn::Exec| {
        let p = e.full_path();
        if let Some(interp) = e.interpreter(contents) {
            return if interp == bash_sh || interp == "/bin/sh" {
                e.script(sh, &interp)
            } else {
                e.refuse(Errno::ENOENT)
            };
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
    // last one's with its output over them (`fs::overlay`; the clone
    // starts from empty ones; what a command deletes, `gc`'s loose
    // objects, stays: outputs have no deletions), and the world
    // an input (the clone and the fetch read the remote as it is now). A
    // command that fails stops the chain: the next waits for an output
    // that never comes.
    let world = purebin_run::world();
    let empty: &'static dyn purebin_posix::fs::Var = Tree::empty().var();
    let mut runs: Vec<&'static Run> = Vec::new();
    let (mut repo, mut copy) = (empty, empty);
    for args in core::iter::once(CLONE).chain(STEPS.iter().copied()) {
        if let Some(last) = runs.last() {
            repo = purebin_posix::fs::overlay(repo, last.output().at("/repo"));
            copy = purebin_posix::fs::overlay(copy, last.output().at("/copy"));
        }
        runs.push(git_tool.run(
            args,
            &[
                root_var.into(),
                store.into(),
                repo.into(),
                copy.into(),
                world.into(),
            ],
        ));
    }
    // The output: each command's status, observed one after another (the
    // next is needed only once the last one is reported).
    let phases: Vec<&'static dyn Job> = runs
        .iter()
        .map(|&r| purebin_run::evaluate(r) as &'static dyn Job)
        .collect();
    k.exit_code(purebin_machine::exit_code::phases(
        &phases,
        move |n, status| report(runs[n], n, status),
    ));
}

fn leak(s: alloc::string::String) -> &'static str {
    alloc::boxed::Box::leak(s.into_boxed_str())
}

/// The clone: the first command.
const CLONE: &[&str] = &["clone", "--depth", "1", URL, "/repo"];

/// Everyday commands after the clone (a survey: each one's exit status).
const STEPS: &[&[&str]] = &[
    &["-C", "/repo", "log", "--oneline", "-1"],
    &["-C", "/repo", "status", "--short", "--branch"],
    &["-C", "/repo", "describe", "--always"],
    &["-C", "/repo", "checkout", "-q", "-b", "work"],
    &[
        "-C",
        "/repo",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "Empty commit",
    ], // runs the post-commit hook
    &[
        "-C",
        "/repo",
        "config",
        "alias.hello",
        "!echo hello from an alias in $(pwd)",
    ],
    &["-C", "/repo", "hello"],
    &["-C", "/repo", "fsck", "--no-progress"],
    &["-C", "/repo", "gc", "-q"],
    &["-C", "/repo", "maintenance", "run"],
    &["-C", "/repo", "submodule", "status"],
    &["clone", "-q", "/repo", "/copy"],
    &["-C", "/copy", "log", "--oneline"],
    &["-C", "/repo", "fetch", "-q", "--depth", "1", "origin"],
];

/// Command `n` (its run `run`) ended with `status`: report, then
/// announce the next.
fn report(run: &'static Run, n: usize, status: u32) {
    let out = run
        .outcome()
        .map(|(_, tree)| tree)
        .unwrap_or_else(Tree::empty);
    if n == 0 {
        println!("git clone exited with {status}");
        for path in [".git/HEAD", ".git/shallow", "README"] {
            let data = out.read(&format!("/repo/{path}"));
            let data = data.as_deref().unwrap_or(b"(missing)\n");
            println!(
                "repo/{path}: {}",
                core::str::from_utf8(data).unwrap_or("?").trim_end()
            );
        }
    } else {
        // What the hook wrote.
        if let Some(hook) = out.read("/hook.txt") {
            print!("{}", core::str::from_utf8(&hook).unwrap_or("?"));
        }
        println!("-> exit {status}");
    }
    if let Some(next) = STEPS.get(n) {
        println!("$ git {}", next.join(" "));
    }
}
