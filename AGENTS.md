# purebin

@README.md

## Working on purebin

History is the git log: each commit message says what changed and why,
with its code size (lines) against the estimate. Docs describe what is,
not how it came to be.

Commit each finished change once its tests pass, without being asked,
on the current branch. Never push or open a pull request, and don't
offer to: the maintainer pushes.

Prefix commands with `export PATH=/opt/homebrew/opt/rustup/bin:$PATH`
if `cargo` is missing (rustup is keg-only).

### Fixing bugs

For every bug found, ask: is there an architecture change (ideally a
simplification) that would have made this bug less likely? If there is,
make that change instead of, or as well as, the local fix, and say in
the commit message which kind of bug it rules out.
