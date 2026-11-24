# git-clone

Kernel for Alpine's git 2.54.1 cloning over HTTPS: `git clone --depth 1
https://github.com/octocat/Hello-World /repo` (the repository
`programs/git-tree` fetches with gix). It prints git's exit status, the
clone's `HEAD`, its `shallow` commit and its README.

- **Processes** (`sys::spawn`): git starts its helpers with `fork` (musl:
  `clone(SIGCHLD)`), then `execve`. `git clone` runs `git remote-https
  origin <url>`, which runs `git-remote-https`; the helper talks HTTPS to
  GitHub and git over pipes; then `git index-pack --stdin` (the pack)
  and `git rev-list --objects` (the connectivity check). The kernel logs
  each exec with its arguments. The exec handler of the `git` template runs `git` for
  `/usr/bin/git` and `/usr/libexec/git-core/git`, the `git-remote-https`
  template for `/usr/libexec/git-core/git-remote-https`, and refuses
  anything else (`ENOENT`).
- **Permissions per template**: only `git-remote-https` has sockets (to
  github.com:443 only), real randomness (TLS keys) and the host's clock
  (certificate dates); git has the files, pipes and the process calls.
- **Lookups before exec**: git runs only what it finds executable on
  `PATH` or in its exec path, so those paths have `Ram::program` entries
  (empty, mode 0755). The binaries come from the template, not the files.
- **The binaries**: 16 packages from Alpine v3.24, pinned by SHA-256,
  downloaded by curl the first time and cached: git (`usr/bin/git`, and
  `usr/libexec/git-core/git-remote-http` as the helper template's binary,
  `Archive::binary_for_template`), musl, the CA bundle, and the libraries
  of git and libcurl (OpenSSL, nghttp2, c-ares, brotli, zstd, libidn2,
  libpsl, libunistring, expat, pcre2, zlib), each package's `usr/lib`
  mounted at `/pkg/<n>` and listed in `/etc/ld-musl-aarch64.path`.
- **Names**: the kernel resolves github.com at boot (`Net::want_outbound`:
  the helper's sockets are only made when git execs it) and git starts
  once `/etc/hosts` is written; curl's resolver (c-ares) reads it. One
  `Net` for the downloads and the helper (one network card).

## Shortcuts taken

- `fork` copies the parent's private pages at once (no copy-on-write
  between processes): fine here, git forks only to exec.
- No signals: `setitimer` (the progress display's timer) is accepted and
  never fires, so git prints no progress.
- c-ares opens a UDP socket once (probing address families): UNSUPPORTED
  (datagrams), it goes on with `/etc/hosts`.
- `getrandom` for git is deterministic (temporary file names); the
  helper's is real (TLS).
- `membarrier` is accepted (one CPU), `fsync` does nothing.
- The test needs the network (GitHub), and clones the branch's head, not
  a pinned commit: if octocat/Hello-World changes, so does the output.
- `~/.gitconfig`: an identity (else git guesses one with a DNS lookup of
  the host name for the reflog), no templates, no maintenance.
