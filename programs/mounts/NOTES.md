# mounts

Kernel for `bin/mounts`: a static musl program (`user/mounts.rs`) that checks
path behavior across a mount point. The kernel mounts a tree at `/mnt`
(written in the program's layer, like the root, though it's named) and one at `/ro`
(`files.mount_read_only`). It tests the library's
`purebin_posix::fs::Files`, not a real application.

Each line prints what happened, so `expected.txt` is the output of the
same binary on a real Linux kernel (7.1, arm64, a Podman VM) with a tmpfs
mounted at `./mnt`, and another at `./ro` that is filled with the same
files and then remounted read-only; identical over two runs (it runs as
root there, as the program does here):

```bash
podman machine start   # if it isn't running; `podman machine stop` afterwards
podman machine ssh 'd=$(mktemp -d) && cd $d && mkdir -p mnt ro deep/store && sudo mount -t tmpfs none mnt && sudo mount -t tmpfs none deep/store && sudo mount -t tmpfs none ro && sudo mkdir ro/sub && printf "read-only data" | sudo tee ro/data.txt >/dev/null && printf x | sudo tee ro/sub/x.txt >/dev/null && sudo mount -o remount,ro ro && cat > ./mounts && chmod +x ./mounts && sudo ./mounts; cd / && sudo umount $d/mnt $d/deep/store $d/ro && sudo rm -rf $d' < bin/mounts
```

What it covers: reading and writing a file on the mount, `..` out of the
mount, the mount point as a directory with its own `st_dev`, the root's
listing showing the mount point, a directory that exists only above a
mount (`deep`, for `deep/store`) listing it, `rename` across the mount
in both directions (`EXDEV`) and within it, `rmdir` of the mount point (`EBUSY`),
`mkdir`, trailing-slash errors and `unlink` on the mount; symbolic links
from the root into the mount and from the mount out of it (`../`); on the read-only
file system: reading, listing, `pread`, `lseek`, and `EROFS` for opening
for writing, creating, `mkdir`, `unlink`, `rmdir`, `rename` within it
(`EXDEV` out of it), `truncate` and `access(W_OK)`.

## Shortcuts taken

- `munmap` frees the pages' RAM, but the addresses are never reused.

## Where the binary comes from

`user/mounts.rs`, built by xtask (rustc, static musl).
