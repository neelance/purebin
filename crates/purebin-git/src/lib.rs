//! Git checkouts: the tree of a repository at a commit, a branch or a tag,
//! fetched by git (nixpkgs' gitMinimal, from the Nix binary cache) as a
//! shallow clone, cached by commit.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
//! let nix = downloads.nix();
//! let git = purebin_git::Git::new(k, nix, net);
//! git.allow(purebin_net::outbound!("github.com", 443));            // where git may connect
//! let main = git.resolve(URL, "main", purebin_run::world());          // the branch, as of the world state
//! let src = git.checkout(URL, main);                                // or a commit id: git.checkout(URL, "7fd1a60...")
//! let run = tool.run(&[], &[src.into()]);                // read-only, tracked; executes once it's here
//! ```
//!
//! **Revisions**: a checkout takes a full commit id (40 hex digits): with
//! a cache hit, no network at all (git isn't even fetched). A name
//! (`HEAD`, a branch, a tag: the commit it points to, a full ref name) is
//! resolved first, as of a world state ([`Git::resolve`], usually with
//! [`world()`](purebin_run::world): the boot time unless
//! `world=` is given): `git ls-remote <url> <name>`, a run whose input is
//! the world, so the same world gives the same commit (one run in a boot;
//! the action cache's labelled record across kernels and boots, if the
//! harness uses it). A branch moves; a new world sees where it is now.
//!
//! **Caching**: the tree of a commit is a record `ac/<key>` (`tree
//! <sha256>`, the action cache's tree format) keyed by the commit id only,
//! so every kernel and every checkout of the same commit shares it.
//!
//! **Fetching**: `git clone --depth 1 --revision <commit> <url> /repo`,
//! a run of the tool `git` (always executed, never from the action
//! cache: it reads the network); its output's `/repo` without `.git` is
//! the tree. git
//! checks every object against its id while it indexes the pack, so the
//! commit id pins the content; the kernel checks that the clone's `HEAD`
//! is that commit. Checkouts of one `Git` run one after another.
//!
//! **The fetcher**: git ([`GIT`], with the downloads' CA bundle,
//! [`purebin_fetch::download::CACERT`]),
//! fetched by [`purebin_fetch::nix`] when a checkout needs it, as
//! processes ([`purebin_posix::spawn`]): git with its files
//! (each command's layer) and pipes, starting git again (`index-pack`,
//! `rev-list`) and `git-remote-https`, the only one with sockets (to the
//! hosts the harness allows, [`Git::allow`]), the host clock (certificate
//! dates) and real randomness (TLS keys).
//!
//! A checkout that can't be had (no such ref, git failed) is logged; its
//! tree stays empty and runs waiting for it don't execute.
//!
//! **Why git and not gitoxide's `gix`**: one git in the repository (the
//! one `programs/git-clone` runs too), only its HTTPS helper on the
//! network, no 20 MB binary embedded in every kernel that checks out, and
//! pins that stay (a store path, not a release asset). The price: a
//! checkout is several processes, and the first fetches git's closure
//! (about 50 MB, cached after; a commit already cached needs neither git
//! nor the network).
//!
//! Shortcuts: file modes aren't kept (every file in a purebin tree is
//! 0755); submodules and LFS files aren't fetched; SHA-1
//! repositories only; the clone stays in RAM (the tree uses its files).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::task::Poll;

use purebin_cache::Cache;
use purebin_fetch::nix::Nix;
use purebin_graph::Node;
use purebin_machine::hash::{hex, sha256};
use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, leak_str};
use purebin_net::{HostOutbound, Net, Sockets};
use purebin_posix::fs::{Tree, Var};
use purebin_run::{In, Run, Tool};

pub mod syscalls;

/// The fetcher: nixpkgs' gitMinimal 2.56.0 for aarch64-linux (Hydra build
/// 352370942).
pub const GIT: &str = "/nix/store/lq3vw8dbnfxql6crlx2jfinppdpgz9j6-git-minimal-2.56.0";
use purebin_fetch::download::CACERT;

/// A checkout's revision: a commit id, or a name resolved on the remote
/// ([`Git::resolve`]).
#[derive(Clone, Copy)]
pub enum Rev {
    Commit(&'static str),
    Resolved(&'static Resolved),
}

/// A commit id (40 hex digits). A name (a branch, a tag) is resolved
/// first, as of a world state: [`Git::resolve`].
impl From<&'static str> for Rev {
    #[track_caller]
    fn from(commit: &'static str) -> Rev {
        assert!(
            is_commit(commit),
            "git: {commit:?} isn't a commit id (40 hex digits): resolve a branch or tag with git.resolve(url, name, world)"
        );
        Rev::Commit(commit)
    }
}

impl From<&'static Resolved> for Rev {
    fn from(r: &'static Resolved) -> Rev {
        Rev::Resolved(r)
    }
}

impl Rev {
    /// As the harness named it (for the log).
    fn name(&self) -> &'static str {
        match self {
            Rev::Commit(c) => c,
            Rev::Resolved(r) => r.name,
        }
    }
}

fn is_commit(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A name (`HEAD`, a branch, a tag, a full ref name) on a remote,
/// resolved to a commit as of a world state ([`Git::resolve`]).
pub struct Resolved {
    url: &'static str,
    name: &'static str,
    /// `git ls-remote <url> <name>`; its stdout in its output.
    run: &'static Run,
}

impl Resolved {
    /// The commit, once its run has its result; why not, if it can't be
    /// had.
    pub fn commit(&self) -> Option<Result<String, String>> {
        let (status, out) = self.run.outcome()?;
        if status != 0 {
            return Some(Err(format!(
                "listing the remote's refs failed (exit {status})"
            )));
        }
        let refs = out.read("/stdout").unwrap_or(purebin_machine::Bytes::EMPTY);
        Some(
            Git::resolve_in(&String::from_utf8_lossy(&refs), self.name)
                .ok_or_else(|| String::from("no such branch, tag or ref on the remote")),
        )
    }
}

/// Known once its run has its result.
impl Node for Resolved {
    fn ready(&self) -> bool {
        self.commit().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.run);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Waiting for its turn (and its revision's resolution).
    Queued,
    /// Look in the cache, else clone.
    Lookup,
    /// git clones.
    Cloning,
    Done,
    Failed,
}

/// A repository at a revision (see the [module docs](self)).
pub struct Checkout {
    url: &'static str,
    rev: Rev,
    commit: RefCell<Option<String>>,
    tree: RefCell<Tree>,
    phase: Cell<Phase>,
    /// Its tree is needed (a goal reaches it): before, git
    /// doesn't work on it.
    demanded: Cell<bool>,
    /// Its tree looked up in the cache (`Lookup`).
    lookup: RefCell<Option<Rc<purebin_cache::Lookup>>>,
}

impl Checkout {
    /// The commit id the revision resolved to, once known.
    pub fn commit(&self) -> Option<String> {
        self.commit.borrow().clone()
    }

    /// True once the tree is here.
    pub fn done(&self) -> bool {
        self.phase.get() == Phase::Done
    }

    /// True if it couldn't be had (logged).
    pub fn failed(&self) -> bool {
        self.phase.get() == Phase::Failed
    }

    /// The cache's record for this commit's tree (its name in `ac`).
    fn key(commit: &str) -> Vec<u8> {
        hex(&sha256(format!("git\0{commit}").as_bytes())).into_bytes()
    }

    fn fail(&self, why: &str) {
        purebin_machine::klog!("git: {} at {}: {why}", self.url, self.rev.name());
        self.phase.set(Phase::Failed);
    }

    fn finish(&self, tree: Tree) {
        *self.tree.borrow_mut() = tree;
        self.phase.set(Phase::Done);
    }
}

/// The checkout's files (empty until it's here): mount the checkout
/// itself (`files.mount("/src", checkout)`). A tracked input: the commit
/// may come from a branch or a kernel argument, neither part of the
/// kernel image, so a cache key holds what was read of it.
impl Var for Checkout {
    fn tree(&self) -> Tree {
        self.tree.borrow().clone()
    }
}

impl From<&'static Checkout> for purebin_posix::fs::Mounted {
    fn from(c: &'static Checkout) -> Self {
        purebin_posix::fs::Mounted::Var(c)
    }
}

/// 0 once its tree is here, 1 if it can't be had (logged).
impl purebin_graph::ExitCode for Checkout {
    fn status(&self) -> Option<u32> {
        if self.done() {
            Some(0)
        } else if self.failed() {
            Some(1)
        } else {
            None
        }
    }
}

impl Node for Checkout {
    fn ready(&self) -> bool {
        self.done()
    }
    /// Needed: git works on it from now on (`Git`, a goal node, does the
    /// work: it resolves or clones it from the store paths, DNS, the
    /// remote, so the kernel stays up).
    fn advance(&self) -> purebin_graph::Step {
        if !self.demanded.replace(true) {
            purebin_graph::Step::Moved
        } else if self.failed() {
            purebin_graph::Step::Waits
        } else {
            purebin_graph::Step::WaitsOutside
        }
    }
}

/// A kernel's git checkouts and their fetcher (see the [module docs](self)).
pub struct Git {
    cache: &'static Cache,
    net: &'static Net,
    /// git, a tool: each command a run on its root, its store and, for
    /// a resolution, the world (`/world`, else an empty tree); its
    /// output, the clone at `/repo` and its stdout at `/stdout`.
    tool: &'static Tool,
    root: &'static dyn Var,
    store: &'static dyn Var,
    no_world: &'static dyn Var,
    /// Where `git-remote-https` may connect.
    outbound: &'static RefCell<Vec<&'static HostOutbound>>,
    checkouts: RefCell<Vec<&'static Checkout>>,
    /// The clone going on, and its run.
    running: RefCell<Option<(&'static Checkout, &'static Run)>>,
}

impl Git {
    /// Checkouts with trees in the cache, fetched over `net` by git from
    /// `nix`'s store (`downloads.nix()`), with real randomness for TLS (a
    /// kernel with git gets the random-number device:
    /// [`host_entropy!`](purebin_posix::host_entropy)). Lives for the rest
    /// of the run.
    pub fn new(k: &mut Kernel, nix: &'static Nix, net: &'static Net) -> &'static Git {
        let entropy = purebin_posix::host_entropy!();
        let cache = nix.cache();
        let (git, cacert) = (nix.closure(GIT), nix.closure(CACERT));
        let root = Tree::empty().dir("/tmp").file(
            "/root/.gitconfig",
            b"[init]\n\ttemplateDir =\n[advice]\n\tdetachedHead = false\n",
        );
        let store = nix.store_of(&[git, cacert]);
        let outbound: &'static RefCell<Vec<&'static HostOutbound>> = Box::leak(Box::default());
        let procs = purebin_posix::spawn::Processes::new();
        // git-remote-https: HTTPS to the allowed hosts (only).
        let remote = procs.program_at(
            k,
            "git-remote-https",
            git.file("libexec/git-core/git-remote-http"),
            move |p, fds, files| {
                syscalls::common(p, fds, files, procs);
                let sockets = Sockets::new(net, fds);
                for dest in outbound.borrow().iter() {
                    sockets.allow_outbound(dest);
                }
                syscalls::remote(p, fds, sockets, entropy);
            },
        );

        // git: its files, pipes to its children, git again and the HTTPS
        // helper as children; no network. Its stdout and the clone are
        // its output. Its runs are labelled: a clone of a commit, and a
        // resolution as of a world state, stand for every kernel.
        let tool = Tool::new(
            k,
            git.file("bin/git"),
            &["/", "/nix/store", "/world"],
            move |p, fds, files| {
                files.mount("/dev", purebin_posix::fs::Dev::new());
                procs.started(p, fds, files);
                syscalls::common(p, fds, files, procs);
                syscalls::git(p, fds, procs);
            },
        );
        tool.env(Box::leak(
            alloc::vec![
                "HOME=/root",
                "GIT_CONFIG_NOSYSTEM=1",
                "GIT_TERMINAL_PROMPT=0",
                leak_str(format!("SSL_CERT_FILE={CACERT}/etc/ssl/certs/ca-bundle.crt").as_bytes())
            ]
            .into_boxed_slice(),
        ));
        tool.stdout_to("/stdout").identity("purebin-git 3");
        let git_t = tool.program();
        // Its children until they exec: git again.
        procs.adopt(git_t, move |p, fds, files| {
            syscalls::common(p, fds, files, procs);
            syscalls::git(p, fds, procs);
        });
        let git_core: &'static str = leak_str(format!("{GIT}/libexec/git-core/").as_bytes());
        procs.on_exec(git_t, move |e| match e.full_path() {
            path if path == format!("{git_core}git-remote-https") => e.run(remote),
            path if path.starts_with(git_core) => e.run(git_t), // git's commands (links to git)
            _ => e.refuse(Errno::ENOENT),
        });
        let git: &'static Git = Box::leak(Box::new(Git {
            cache,
            net,
            tool,
            // Its root with /etc/hosts (the hosts it may reach, resolved
            // at boot).
            root: net.with_hosts(root),
            store,
            no_world: Tree::empty().var(),
            outbound,
            checkouts: RefCell::default(),
            running: RefCell::new(None),
        }));
        purebin_run::graph::goal(git); // the scheduler runs git
        git
    }

    /// git may connect to `dest` (and to nothing else outside).
    pub fn allow(&self, dest: &'static HostOutbound) -> &Self {
        self.net.want_outbound(dest); // resolved at boot: /etc/hosts
        self.outbound.borrow_mut().push(dest);
        self
    }

    /// The repository at `url` (`https://...`) at revision `rev`: a commit
    /// id, or a name resolved as of a world state ([`resolve`](Self::resolve)).
    /// Lives for the rest of the run.
    pub fn checkout(&'static self, url: &'static str, rev: impl Into<Rev>) -> &'static Checkout {
        let rev = rev.into();
        let c: &'static Checkout = Box::leak(Box::new(Checkout {
            url,
            rev,
            commit: RefCell::new(None),
            tree: RefCell::new(Tree::empty()),
            phase: Cell::new(Phase::Queued),
            demanded: Cell::new(false),
            lookup: RefCell::new(None),
        }));
        self.checkouts.borrow_mut().push(c);
        c
    }

    /// `name` (`HEAD`, a branch, a tag or a full ref name) on the
    /// repository at `url`, resolved to a commit as of `world` (usually
    /// [`world()`](purebin_run::world)): the remote's answer is
    /// that world's, the same for every resolution with it (one run in a
    /// boot; from the action cache, if the harness uses it, across kernels
    /// and boots). Give it to [`checkout`](Self::checkout). Lives for the
    /// rest of the run.
    pub fn resolve(
        &'static self,
        url: &'static str,
        name: &'static str,
        world: impl Into<In>,
    ) -> &'static Resolved {
        let run = self.tool.run(
            &["ls-remote", url, name],
            &[self.root.into(), self.store.into(), world.into()],
        );
        Box::leak(Box::new(Resolved { url, name, run }))
    }

    /// `rev`'s commit in `git ls-remote` output: lines `<id>\t<ref>`; an
    /// annotated tag also has `<commit>\t<ref>^{}` (what it points to).
    fn resolve_in(refs: &str, rev: &str) -> Option<String> {
        let wanted = [
            String::from(rev),
            format!("refs/heads/{rev}"),
            format!("refs/tags/{rev}"),
        ];
        let id_of = |name: &str| {
            refs.lines().find_map(|l| {
                l.split_once('\t')
                    .filter(|(_, n)| *n == name)
                    .map(|(id, _)| String::from(id))
            })
        };
        wanted
            .iter()
            .find_map(|w| id_of(&format!("{w}^{{}}")).or_else(|| id_of(w)))
    }

    /// The commit's tree from the cache, once the host answered `c`'s
    /// lookup.
    fn from_cache(&self, c: &Checkout, commit: &str) -> Poll<Option<Tree>> {
        let lookup = c
            .lookup
            .borrow_mut()
            .get_or_insert_with(|| self.cache.lookup())
            .clone();
        let found = self.cache.named_tree(&lookup, &Checkout::key(commit));
        if found.is_ready() {
            *c.lookup.borrow_mut() = None;
        }
        found
    }

    /// The clone at `/repo` in `out` (a clone's output) as a tree without
    /// `.git`, if its `HEAD` is `commit`.
    fn take_clone(out: &Tree, commit: &str) -> Result<Tree, String> {
        let head = out
            .read("/repo/.git/HEAD")
            .unwrap_or(purebin_machine::Bytes::EMPTY);
        if head.trim_ascii() != commit.as_bytes() {
            return Err(format!(
                "the clone's HEAD is {:?}, not {commit}",
                String::from_utf8_lossy(head.trim_ascii())
            ));
        }
        Ok(out.at("/repo").remove("/.git"))
    }

    /// The next step of checkout `c`. True if something happened.
    fn step(&self, c: &'static Checkout) -> bool {
        match c.phase.get() {
            Phase::Queued => {
                let commit = match c.rev {
                    Rev::Commit(commit) => commit.to_ascii_lowercase(),
                    Rev::Resolved(r) => match r.commit() {
                        None => return false,
                        Some(Err(why)) => {
                            c.fail(&why);
                            return true;
                        }
                        Some(Ok(commit)) => {
                            purebin_machine::klog!("git: {} at {} is {commit}", r.url, r.name);
                            commit
                        }
                    },
                };
                *c.commit.borrow_mut() = Some(commit);
                c.phase.set(Phase::Lookup);
                true
            }
            Phase::Lookup => {
                let commit = c.commit().expect("git: a commit");
                let Poll::Ready(cached) = self.from_cache(c, &commit) else {
                    return false;
                };
                if let Some(tree) = cached {
                    purebin_machine::klog!(
                        "git: {} at {} ({commit}) from the cache",
                        c.url,
                        c.rev.name()
                    );
                    c.finish(tree);
                    return true;
                }
                purebin_machine::klog!("git: cloning {} at {commit}", c.url);
                let run = self.tool.run(
                    &[
                        "clone",
                        "-q",
                        "--depth",
                        "1",
                        "--revision",
                        &commit,
                        c.url,
                        "/repo",
                    ],
                    &[self.root.into(), self.store.into(), self.no_world.into()],
                );
                *self.running.borrow_mut() = Some((c, run));
                c.phase.set(Phase::Cloning);
                true
            }
            Phase::Cloning | Phase::Done | Phase::Failed => false,
        }
    }

    /// A clone of `c` has its result: its exit status and output.
    fn cloned(&self, c: &'static Checkout, status: u32, out: Tree) {
        if status != 0 {
            return c.fail(&format!("the clone failed (exit {status})"));
        }
        let commit = c.commit().expect("git: a commit");
        match Self::take_clone(&out, &commit) {
            Ok(tree) => {
                let stored = self
                    .cache
                    .put_named_tree(&Checkout::key(&commit), &tree.view()); // done later
                if let Err(e) = stored {
                    purebin_machine::klog!(
                        "git: storing {commit} in the cache failed: errno {}",
                        e.0
                    );
                }
                purebin_machine::klog!("git: {} at {commit} checked out", c.url);
                c.finish(tree);
            }
            Err(why) => c.fail(&why),
        }
    }
}

/// git's work is a goal of the kernel's graph, ready while no checkout
/// waits for it: the scheduler runs git (one command at a time).
impl Node for Git {
    fn ready(&self) -> bool {
        self.running.borrow().is_none() && self.next().is_none()
    }

    /// The clone going on; else the resolution the next checkout waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some((_, run)) = &*self.running.borrow() {
            return each(*run);
        }
        if let Some(c) = self.next()
            && c.phase.get() == Phase::Queued
            && let Rev::Resolved(r) = c.rev
        {
            each(r);
        }
    }

    /// A run has its result: take it. Else the first checkout that isn't
    /// done takes its next step.
    fn advance(&self) -> purebin_graph::Step {
        let outcome = self.running.borrow().as_ref().map(|(_, run)| run.outcome());
        match outcome {
            Some(None) => return purebin_graph::Step::Waits,
            Some(Some((status, out))) => {
                let (c, _) = self.running.borrow_mut().take().unwrap();
                self.cloned(c, status, out);
                return purebin_graph::Step::Moved;
            }
            None => {}
        }
        if self.next().is_some_and(|c| self.step(c)) {
            purebin_graph::Step::Moved
        } else {
            purebin_graph::Step::Waits
        }
    }
}

impl Git {
    /// One at a time: the first needed checkout that isn't done.
    fn next(&self) -> Option<&'static Checkout> {
        self.checkouts
            .borrow()
            .iter()
            .copied()
            .find(|c| c.demanded.get() && !matches!(c.phase.get(), Phase::Done | Phase::Failed))
    }
}
