# git-clone

Kernel for git (nixpkgs' gitMinimal 2.56.0, aarch64-linux, glibc):
`git clone --depth 1 https://github.com/octocat/Hello-World /repo` (the
repository `programs/git-tree` checks out), then everyday commands
in the clone, one after another (runs of the tool `git` in
`purebin_machine::exit_code::phases`: once a command's status is known, the
harness reports it and the next run is needed): `log`, `status`, `describe`, `checkout -b`,
`commit` (with a `post-commit` hook), an alias (`!echo ...`, run by the
shell), `fsck`, `gc`, `maintenance run`, `submodule status` (a shell
script), `clone` of the clone (local transport: `sh -c 'git-upload-pack
...'`), and `fetch` over HTTPS again. It prints each command's output
and exit status.

- **The binaries** come from the Nix binary cache (`purebin_fetch::nix`): git's
  store path is pinned in the harness; its closure (31 store paths: 50
  MB to download, 166 MB unpacked; glibc, curl, OpenSSL, bash,
  coreutils, sed, grep, gettext, ...) is fetched, every narinfo's
  signature and NAR's hash checked, and cached; plus nixpkgs' CA bundle.
  The binaries name their loader, libraries and tools by store path, so
  the store mounted at `/nix/store` is all the setup there is.
- **Processes** (`purebin_posix::spawn`): git forks (glibc's `fork`:
  `CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`) and execs, by store path:
  git's commands (links to `git`), `git-remote-https`, git's message
  helper, bash, coreutils (one multi-call binary), sed, grep, gettext's
  `gettext` and `envsubst`; anything else is refused. A file whose `#!`
  line names bash's `sh` or `/bin/sh` (git's scripts, the hook) runs with
  bash (`e.interpreter`, `e.script`). git's scripts also expect
  coreutils, sed and grep on `PATH`.
- **Permissions per program**: only `git-remote-https` has sockets (to
  github.com:443 only); git and the shell have the files, pipes and the
  process calls; the tools have files only. All have the clock and
  randomness.
- **Names**: the kernel resolves github.com at boot
  (`Net::want_outbound`) and git starts once `/etc/hosts` is there (its root is
  `net.with_hosts(root)`: a variable, ready once the names resolved).
  One `Net` for the downloads and the helper (one network card).
- **The working directory** is inherited (`git -C /repo` then its
  children start in `/repo`).

## Shortcuts taken

- `fork` copies the parent's private pages at once (no copy-on-write
  between processes): fine here, git forks only to exec.
- No signals: `setitimer` (the progress display's timer) is accepted and
  never fires, so git prints no progress.
- Process groups and sessions: every process leads its own; `setpgid`
  does nothing.
- glibc asks nscd over a Unix socket before reading `/etc/passwd`: the
  local programs' `socket` is `ENOSYS`; `/etc/passwd` has root.
- The commits' dates are fixed by the harness (`GIT_AUTHOR_DATE`,
  `GIT_COMMITTER_DATE`), so their ids are the same every run though the
  clock is real; `membarrier` is `ENOSYS` (none of the programs calls it), `fsync`
  does nothing.
- The test needs the network (GitHub), and clones the branch's head, not
  a pinned commit: if octocat/Hello-World changes, so does the output.
- `~/.gitconfig`: an identity (else git guesses one with a DNS lookup of
  the host name for the reflog), no templates, no automatic
  maintenance (`maintenance run` and `gc` are run explicitly).
- Fixed author and committer dates (`GIT_*_DATE`): the same commit ids
  every run.
- **Each command is a run** of the tool `git`, a chain: its inputs at
  `/repo` and `/copy` are the last command's inputs there with its
  output over them (`purebin_posix::fs::overlay`; the clone's, empty
  trees), and its output is what it wrote: in the repositories, and the
  hook's note. Each writes in a layer of its own, so nothing else
  carries over. Shortcut: outputs have no deletions, so what a command
  deletes stays in the next one's repositories (`gc`'s loose objects and
  refs it packed, besides the pack: git doesn't mind; the kernel reports
  each on stderr). A failed command stops the chain:
  the next waits for an output that never comes (the kernel exits with
  105, naming it). The next command is needed, so started, only once the
  last one was reported. The hook is in `/hooks` (`core.hooksPath` in
  `~/.gitconfig`), not in the clone: the harness doesn't change a
  command's output.
- The hook writes to `/hook.txt` (git sends hooks' stdout to
  stderr), in the commit's output (`/tmp` isn't), which the harness
  prints.
- The store is in RAM (166 MB); a boot reads each store path's NAR from
  the cache (kept decompressed) and unpacks it: one copy of the files,
  ELF files page-aligned, so every process maps the same pages of libc
  and git (copy-on-write) instead of copying them.
