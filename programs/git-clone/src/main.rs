//! Kernel for git (nixpkgs' gitMinimal): `git clone --depth 1` of a
//! GitHub repository over HTTPS, then everyday commands in the clone
//! (commit with a hook, an alias, fsck, gc, maintenance, submodule, a
//! local clone, fetch).
//!
//! git starts other programs with fork and exec (`purebin_posix::spawn`):
//! git itself, its HTTPS helper, its shell scripts (bash) and the tools
//! they name (coreutils, sed, grep). What each exec runs is decided here,
//! by store path, and only the HTTPS helper may reach the network.
//! Everything comes from the Nix binary cache (`purebin_fetch::nix`): one
//! store path pinned, its closure checked and cached. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::{iter, str};

use purebin_fetch::download::Downloads;
use purebin_git::syscalls;
use purebin_machine::syscall::Errno;
use purebin_machine::{Bytes, Failure, Kernel, Process, print, println};
use purebin_net::{Net, Sockets};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Dev, Files, Tree, Var};
use purebin_posix::spawn::{Exec, Processes};
use purebin_posix::{fs, process, random, signal, time};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

const URL: &str = "https://github.com/octocat/Hello-World";

/// nixpkgs' gitMinimal 2.56.1, from Hydra evaluation 1832688 of `nixpkgs:unstable`, as every pin here.
const GIT: &str = purebin_fetch::pin!(aarch64: "/nix/store/80cz6fzgn3qg0saqcp3031gjf9giwg31-git-minimal-2.56.1", x86_64: "/nix/store/yny85c6c9zy1kgyqgzyz1s08dxd9xv7i-git-minimal-2.56.1");
/// In git's closure: the shell and tools its scripts name by store path.
const BASH: &str = purebin_fetch::pin!(aarch64: "/nix/store/sk3qm046hqqliagrn2kc5zyikrjg2fnm-bash-5.3p20", x86_64: "/nix/store/1cyiaq51190ixf0i9zs3rk4wqrfcxsvl-bash-5.3p20");
const COREUTILS: &str = purebin_fetch::pin!(aarch64: "/nix/store/fb9k5vj51n3anv86i0cbq7p8bn95x1vi-coreutils-9.12", x86_64: "/nix/store/g57zg1bh6jvpzvzdpn0x6dlkcdfh55wm-coreutils-9.12");
const SED: &str = purebin_fetch::pin!(aarch64: "/nix/store/bx145wfrm0pw4rl3j5blc3l9v7nha2lj-gnused-4.10", x86_64: "/nix/store/xk4m40bir79r77dpd4fhn07mqglby6mx-gnused-4.10");
const GREP: &str = purebin_fetch::pin!(aarch64: "/nix/store/fmsmgn2li8xjnkxamyw0m8glw38r428s-gnugrep-3.12", x86_64: "/nix/store/3fpypqjc14mk3ijpibayff6kcyw4vaqn-gnugrep-3.12");
const GETTEXT: &str = purebin_fetch::pin!(aarch64: "/nix/store/p48i8r1f56nis1a60wh3vy36cxxmps4i-gettext-1.0", x86_64: "/nix/store/yyc22pkw4x9mm3dii976naff935669zb-gettext-1.0");
/// Mozilla's CA bundle (nixpkgs' cacert 3.131.1).
const CACERT: &str = purebin_fetch::pin!(aarch64: "/nix/store/7vkkfpyfh7h96xapfqsnk3m6g998q17c-nss-cacert-3.131.1", x86_64: "/nix/store/59xjwn1gim9ig7vq4fsad01rkmz31ry2-nss-cacert-3.131.1");

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    // One network: the downloads' and git-remote-https' connections.
    let downloads = Downloads::new(k, cache, net);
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
    // An identity, which the reflog names; without it git guesses one from
    // /etc/passwd and a DNS lookup of the host name. No automatic
    // maintenance, and hooks from /hooks.
    let root = root.file("/root/.gitconfig", b"[user]\n\tname = Ada\n\temail = ada@example.com\n[init]\n\ttemplateDir =\n[maintenance]\n\tauto = false\n[gc]\n\tauto = 0\n[core]\n\thooksPath = /hooks\n");
    // git runs the hook with the shell (see the exec handler).
    let root = root.file(
        "/hooks/post-commit",
        b"#!/bin/sh\necho \"post-commit hook: $(git log -1 --format=%s)\" > /hook.txt\n",
    );
    let root = root.dir("/tmp");
    let root = root.file("/etc/passwd", b"root:x:0:0:root:/root:/bin/sh\n");
    let store = nix.store_of(&[git, bash, coreutils, sed, grep, cacert, gettext]); // git starts once all are here
    // The root with /etc/hosts: git starts once GitHub's address is known.
    let root: &'static Tree = Box::leak(Box::new(root)); // the exec handler reads it
    let root_var = net.with_hosts(root.clone());

    let github = purebin_net::outbound!("github.com", 443);
    net.want_outbound(github); // resolved at boot: /etc/hosts
    let procs = Processes::new();

    // What every program here gets: git's own base from
    // purebin_git::syscalls, and what bash and the tools ask for besides.
    let common = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        syscalls::common(p, fds, files, procs);
        purebin_machine::syscalls!(p, {
            GETRESUID       => process::getresuid_root,
            GETRESGID       => process::getresuid_root,
            UMASK           => process::umask,
            GETPGID         => process::getpgid_own,
            SETPGID         => process::setpgid_ignore,
            GETRUSAGE       => process::getrusage,
            SIGALTSTACK     => signal::sigaltstack_ignore,
            PRCTL           => purebin_posix::ignore, // a process's name (coreutils)
        });
    };
    // The clock and randomness (temporary file names), for the tools.
    let local = move |p: &'static Process| {
        purebin_machine::syscalls!(p, {
            SOCKET          => purebin_posix::unavailable, // glibc asks nscd first, then reads /etc/passwd
            CLOCK_GETTIME   => time::clock_gettime,
            GETTIMEOFDAY    => time::gettimeofday,
            GETRANDOM       => random::getrandom,
        });
    };

    // git-remote-https: HTTPS to GitHub, nothing else.
    let remote = procs.program_at(
        k,
        "git-remote-https",
        git.file("libexec/git-core/git-remote-http"),
        move |p, fds, files| {
            common(p, fds, files);
            let sockets = Sockets::new(net, fds);
            sockets.allow_outbound(github);
            syscalls::remote(p, fds, sockets);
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
        syscalls::git(p, fds, procs); // as git: the clock, fork/exec
    });

    // git, a tool: each command is a run on the root, the store and the
    // repositories as the last command left them, with no network of its
    // own. A run's output is what it wrote: the repositories' changes and
    // the hook's note.
    let git_tool = Tool::new(
        k,
        git.file("bin/git"),
        move |p, fds, files| {
            files.mount("/dev", Dev::new());
            procs.started(p, fds, files);
            common(p, fds, files);
            syscalls::git(p, fds, procs);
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
    let git_tool = git_tool
        .env(Box::leak(env.into_boxed_slice()))
        .mount("/", root_var)
        .mount_read_only("/nix/store", store);
    let world = purebin_run::world();
    let empty: &'static dyn Var = Tree::empty().var();
    // Its runs' program: every command mounts its repositories and the
    // world at the same points.
    let git_t = git_tool
        .mount("/repo", empty)
        .mount("/copy", empty)
        .mount("/world", world)
        .program();
    // Its processes' children, until they exec git again.
    procs.adopt(git_t, move |p, fds, files| {
        common(p, fds, files);
        syscalls::git(p, fds, procs);
    });

    // Who may start what, by store path: git's commands, its helpers, the
    // shell and the tools its scripts name. A script runs with bash when
    // its #! line names bash or /bin/sh. Only git starts the HTTPS helper.
    let git_core = leak(format!("{GIT}/libexec/git-core/"));
    let contents = move |path: &str| -> Option<Bytes> {
        match path.strip_prefix("/nix/store/") {
            Some(rel) => store.tree().read(rel),
            None => root.read(path),
        }
    };
    let bash_sh = leak(format!("{BASH}/bin/sh"));
    let decide = move |e: &Exec| {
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

    // The commands are a chain of runs. Each one's repositories are the
    // last one's with its output over them (`fs::overlay`); the clone
    // starts from empty ones. What a command deletes (`gc`'s loose objects)
    // stays, since outputs have no deletions. The world is an input
    // because the clone and the fetch read the remote as it is now. A
    // command that fails stops the chain: the next waits for an output
    // that never comes.
    let mut runs: Vec<&'static Run> = Vec::new();
    let (mut repo, mut copy) = (empty, empty);
    for args in iter::once(CLONE).chain(STEPS.iter().copied()) {
        if let Some(last) = runs.last() {
            repo = fs::overlay(&[repo, last.output().at("/repo")]);
            copy = fs::overlay(&[copy, last.output().at("/copy")]);
        }
        runs.push(
            git_tool
                .mount("/repo", repo)
                .mount("/copy", copy)
                .mount("/world", world)
                .run(args),
        );
    }
    // Each command's status, observed one after another: the next is
    // needed only once the last one is reported.
    async move {
        let mut status = 0;
        for (n, &run) in runs.iter().enumerate() {
            status = purebin_machine::exit::code(purebin_run::wait(run).await);
            report(run, n, status);
        }
        purebin_machine::exit::status(status)
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

const CLONE: &[&str] = &["clone", "--depth", "1", URL, "/repo"];

/// Everyday commands after the clone, a survey of each one's exit status.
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

/// Reports command `n`'s run and status, then announces the next.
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
                str::from_utf8(data).unwrap_or("?").trim_end()
            );
        }
    } else {
        if let Some(hook) = out.read("/hook.txt") {
            print!("{}", str::from_utf8(&hook).unwrap_or("?"));
        }
        println!("-> exit {status}");
    }
    if let Some(next) = STEPS.get(n) {
        println!("$ git {}", next.join(" "));
    }
}
