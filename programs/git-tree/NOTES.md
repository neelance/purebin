# git-tree

Kernel for `purebin_git`: the tree of `octocat/Hello-World` (GitHub) at a
revision given when the kernel starts, printed with its commit. A
program to try by hand, not a test (no `expected.txt`): `checkout-key`
tests checkouts, by commit and by branch.

```bash
cargo xtask run git-tree                 # the pinned commit 7fd1a60
cargo xtask run git-tree rev=master      # a branch: resolved on the remote every boot
cargo xtask run git-tree rev=test        # another branch (another commit)
```

The revision is a kernel argument (`purebin_machine::kernel_arg!("rev")`), not
part of the kernel image, so every revision runs the same kernel. A
commit id needs no network once its tree is in the cache
(the action cache), and then git isn't even fetched; a
branch or tag is resolved with `git ls-remote` as of the world
(`git.resolve(.., purebin_run::world())`: the boot time, so at every boot,
unless `world=` is given, which takes an earlier boot's answer from the
cache), then looked up by its commit. The fetcher is git from the Nix store (`purebin_git`,
`purebin_fetch::nix`): only its HTTPS helper may reach the network, github.com:443
only.

## Shortcuts taken

- `master` and `test` were checked by hand (7fd1a60 and b3cbd5b,
  CONTRIBUTING.md and README), and an unknown branch fails with a log
  line and exit 1.
- No program reads the tree: setup's `async` block waits for it
  (`purebin_run::tree`) and prints it.
