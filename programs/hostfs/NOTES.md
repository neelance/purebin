# hostfs

Kernel for `bin/hostfs`: a static musl program (Rust calling musl's
functions, source in `user/`) that reads a host directory mounted read-only at `/app`. The
directory is `share/`, declared in the harness with
`purebin_host::Host::new(purebin_host::host_dir!("../share"))`; xtask finds the
declaration in the kernel image and serves the directory's trees to the
kernel (read-only). It checks reading files, `stat` (modes, sizes),
sorted listings with `d_type`, `readlink`, links followed to a file and
through a directory, a dangling link, a path of more than 16 names, a
93 KB file (more than one of the channel's 64 KiB buffers) read in small pieces
and after `lseek`, and the errors of a read-only mount (`ENOENT`, `ENOTDIR`,
`EROFS` for writing, creating, `mkdir`, `unlink`, `access(W_OK)`).

The same directory is also mounted writable at `/work`, where writes go
to the program's layer, never to `share/`. There the program renames
and truncates files it never opened, whose bytes aren't here yet: both
wait for them. These last five lines of `expected.txt` were written by
hand (on Linux they would change `share/`).

The program sorts listings itself (file systems differ in order), and
prints no inode numbers, link counts or times. `expected.txt` is the output
of the same binary on Linux (7.1, arm64, a Podman VM), but for those
last lines, identical over two runs, with `share/` bind-mounted read-only at `/app` in a chroot:

```bash
COPYFILE_DISABLE=1 tar --no-xattrs -cf /tmp/hostfs.tar bin/hostfs share
podman machine ssh 'd=$(mktemp -d) && cd $d && tar xf - && mkdir -p r/app && cp bin/hostfs r/ && sudo mount --bind $d/share r/app && sudo mount -o remount,bind,ro r/app && sudo chroot r /hostfs; sudo umount r/app; cd / && rm -rf $d' < /tmp/hostfs.tar
```

Shortcuts: see `crates/purebin-host/src/dir.rs` (read-only, listed whole,
host times not shown; xtask hashes the directory, `xtask/src/host_tree.rs`).
