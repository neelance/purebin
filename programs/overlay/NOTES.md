# overlay

`bin/overlay` (Rust on musl, `user/overlay.rs`), a tool, changes its inputs:
it appends to a file of the tree at `/in`, deletes a file and makes it
again, deletes a directory, puts a link in its place (a path through it
follows the link) and makes the directory again (empty: nothing of the
one below shows through), renames a file, maps one shared and writes the
mapping, and tries to write the read-only mount at `/store`. It prints
what it sees after each change. Everything goes into its layer
(`fs/overlay.rs`): the second run (`again`, after the first:
`purebin_machine::exit_code::phases`) sees the inputs as they were and nothing
of the first run's files. `/store` is mounted read-only
(`tool.read_only`).

The expected output is the kernel's, not Linux's; on Linux the same
would need an overlayfs over the input (without `redirect_dir`: renaming
a directory with entries below is `EXDEV` there too).

## Where the binary comes from

`user/overlay.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).
