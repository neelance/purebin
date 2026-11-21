# Friction log: sqlite3

Written as I went.

1. **Scaffold / setup** — no friction. `xtask new` worked; the guide's setup
   function covers `k.program` argv, `k.file`, `k.stdin`. I had to guess that
   putting `queries.sql` in `files/` and embedding it with `include_bytes!`
   for `k.stdin` was the intended pattern (not stated, but obvious).

2. **Starting set.** I added the "Static musl C" + "Reading files" typical
   sets up front; that was close, but missed `rt_sigaction`/`rt_sigprocmask`,
   `sched_getaffinity` (zig's musl allocator... or sqlite's own), `getpid`,
   `getuid`/`geteuid`, `clock_gettime`, `pread64`. Each cost one run. The
   table lists the handlers but the "typical sets" don't mention `PREAD64`,
   or what a *database* program (pread/locks/fsync/getpid) needs.
   *Would have helped:* a "Database / SQLite-like" typical set, and a hint
   to pre-register everything in the table that's harmless (signals, ids).

3. **`faccessat#48` has no ready-made handler.** Had to write one; I had to
   read `purebin/src/sys/fs.rs` (private `lookup`) to see how paths resolve,
   and ended up using `ctx.fs().lookup()`. `faccessat`/`access` is common
   (shells, SQLite, Lua `io.open` doesn't). *Would have helped:* a library
   `sys::fs::faccessat` ("exists → 0").

4. **`fcntl` F_SETLK failed with EINVAL, which showed up as a baffling
   "disk I/O error (10)" with no stop report** — the ready-made fcntl
   returned an error the program didn't handle gracefully. Only `trace`
   revealed `fcntl#25(0x3, 0x6, ...) = -22`. The trace prints raw cmd `0x6`,
   not `F_SETLK`; I had to know the number. *Would have helped:* decode fcntl
   commands in trace, and mention in the guide "when the program reports
   an error you didn't expect, run `trace` and look for negative results".
   Also a `sys::io::fcntl_locks_granted` handler would be reusable.

5. **Missing HOME warning** on stderr — harmless, but the task said no env,
   so cannot be silenced; fine.

6. **Shell tooling:** my `sed -i` one-liner failed on macOS (BSD sed needs
   `-i ''`) and the Edit tool is simpler; not a purebin issue.

Iterations: 10 `cargo xtask run` (plus 2 `trace`). Final run passes.

Verdict: smooth. The loop and stop reports are good; every missing syscall
was one suggested line. The only real hurdles were no-handler syscalls
(`faccessat`, `fcntl` locks) and an error that surfaced as an application
message instead of a stop. Total effort: well under an hour.
