# links

Kernel for `bin/links`: a static musl program (Rust calling
musl's functions) that checks
symbolic links: creating and reading them, `stat` vs `lstat`, following
through a file, a directory (and `..` after it), a chain, a loop
(`ELOOP`), `O_NOFOLLOW`, dangling links (and `O_CREAT` creating the
target), relative `../` and absolute targets, trailing slashes, `mkdir`
over a link, renaming and unlinking a link (not its target), `rmdir` of a
link, and `d_type` in listings. It tests the library (`purebin_posix::fs::Files`
path resolution, links in the layer and in trees), not an application. Links across mount
points are checked in `programs/mounts`.

Each line prints what happened, so `expected.txt` is the output of the
same binary on a real Linux kernel (7.1, arm64, a Podman VM), identical
over two runs:

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && cat > ./links && chmod +x ./links && ./links; cd / && rm -rf $d' < bin/links
```

Paths and link targets are relative (absolute ones only dangle), so it can
run in a temporary directory there; purebin resolves them against `/`.
The listing is printed sorted (Linux lists in hash order).

## Shortcuts taken

- `munmap` frees the pages' RAM, but the addresses are never reused.

## Where the binary comes from

`user/links.rs`, built by xtask (rustc, static musl).
