# git-local

Kernel for Alpine's git 2.54.1 (dynamically linked against musl), run on
local commands only: `init`, `add`, `commit`, `status`, `log`,
`cat-file`, `diff`. None of them starts another program; cloning would
(`git-remote-https`), which needs spawn/exec (`docs/PROCESSES.md`).

- **The binaries**: four packages from Alpine v3.24 (`git`, `musl`,
  `zlib`, `pcre2`), pinned by SHA-256, downloaded by curl the first time
  (`sys::download`, one parallel run) and cached. An `.apk` is a tar in
  three concatenated gzip members; the archive code reads them as one.
  git is `binary_for(usr/bin/git)`; the other packages are trees mounted
  at `/lib` (musl's loader, which is also its libc) and `/pkg/zlib`,
  `/pkg/pcre2`, listed in `/etc/ld-musl-aarch64.path` (where musl's
  loader looks for libraries). git starts once all four are there
  (`start_after` each archive).
- **The commands** run one after another: a `Subsystem` restarts the
  program with the next argv (`set_argv`) once it exits, and writes the
  files between steps. Fixed author dates and identity make the commit
  ids the same as git on a Mac computes for the same inputs (checked).
- **What purebin gained for it**: a working directory (`files.chdir()`,
  `files.getcwd()`; git `-C` and `init` use it), `/dev/null` and
  `/dev/zero` (`sys::fs::Dev`), `faccessat(X_OK)` on directories, and
  `files.linkat()` answering `EPERM` (no hard links), after which git
  renames its object files into place instead.

## Shortcuts taken

- `getrandom` gives the same bytes every run (git's temporary file names).
- `~/.gitconfig` turns off automatic maintenance (`maintenance.auto`,
  `gc.auto`): it would start another git process.
- Alpine replaces a package's file when it updates it: a pinned URL can
  disappear from the mirror. The cache keeps working; a fresh cache then
  needs new pins.
