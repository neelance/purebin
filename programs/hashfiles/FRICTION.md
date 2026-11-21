# Friction log: hashfiles

Written as I went. Each entry: what I was trying to do, what happened, what
would have helped.

1. **Scaffold** — no friction. `xtask new` worked first try; its "next" hints
   matched the guide. Copying `user/`, `files/`, `expected*` in by hand was
   obvious from the hints.

2. **Choosing the starting handler set (guessing).** The guide lists a
   "Rust std (musl)" set and a "Reading files (musl stdio)" set. I started
   from Rust std plus `OPENAT`/`READ`/`CLOSE`, deliberately leaving out the
   stdio-specific `READV`/`LSEEK`. Right call (neither is used), but the
   guide doesn't say what *Rust std's* file reading needs, so the next three
   runs were each one missing syscall (`fcntl`, `fstat`, `newfstatat`).
   *Would have helped:* a "Rust std reading files" line in the typical sets.
   I added one to the guide.

3. **`fcntl#25(0x3, 0x2, 0x1)` had no ready-made handler.** The stop report
   said "no ready-made handler; write one". I had to know from Linux/musl
   knowledge that `0x2` is `F_SETFD`, `0x1` is `FD_CLOEXEC`, and that musl's
   `open` issues it after every `O_CLOEXEC` open (the `lr` = `open+0x68`
   pointed in the right direction, which was useful). Every Rust std program
   that opens a file will hit this, so I added `sys::io::fcntl_cloexec` to the
   library and to `sys::ALL` (+ guide table).
   *Would have helped:* the handler existing; failing that, decoding `fcntl`
   cmd names in the stop line the way paths are quoted.

4. **Writing a library handler meant reading library source.** To return
   `EBADF` for a bad fd I needed `ctx.fs().get(fd)`; the guide mentions
   `ctx.fs()` only as "see `purebin/src/fs.rs`". I read `sys/mod.rs`,
   `sys/io.rs` and `fs.rs`. Short and clear files, so cheap — but the guide's
   `Ctx` paragraph could list `ctx.fs().get(fd)` (validate an fd) alongside
   `user_bytes` etc.

5. **Unclear whether a library handler also needs a guide update.** The guide
   says "add it as a `pub fn` in `purebin/src/sys/` and to the `ALL` list"
   but not "and to the Ready-made handlers table in this guide". I updated
   the table anyway; the instruction should say so, or the table will drift.

6. **Confusing trace output.** `cargo xtask trace` printed
   `munmap#215(0x2000038000 "XQ)", 0x31000)` — the address argument of
   `munmap` rendered as a quoted string, as if it were a path. It's just
   heap bytes that happen to look like text. Harmless, but briefly made me
   wonder whether munmap was being passed a string. *Would have helped:* only
   quoting arguments that the syscall table marks as `char *`.

7. **Minor: is updating `docs/PLAN.md` my job?** CLAUDE.md says PLAN.md holds
   milestone status, and M5 lists hashfiles as "next". I left it to the
   session that runs M5 rather than guess the wording.

8. **Not friction, worth noting:** the binary didn't use `statx` (I expected
   Rust std to try it first and need an `ENOSYS` fallback). The loop handled
   this without me having to know — that's the workflow working as intended.

## Totals

- `cargo xtask run` iterations: **4** (fcntl stop, fstat stop, newfstatat
  stop, correct output). Plus 2 `cargo xtask trace` runs (to confirm every
  registered handler is used and inspect memory use) and 2 `cargo xtask test`
  runs.
- No build/tool problems (rustup PATH note in CLAUDE.md was sufficient).

## Verdict

Smooth. The stop-report loop is the core of the experience and it works:
each stop named the syscall, the calling function, and (when one existed) the
exact line to paste. The only real gap was a common Rust-std syscall
(`fcntl F_SETFD`) without a ready-made handler, which required Linux
knowledge and a short read of library source. With that handler and the new
typical-set line now in the library/guide, a next Rust-std file reader should
need about one run.
