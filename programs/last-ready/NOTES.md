# last-ready

Three runs of the tool "copy" (`user/copy.c`: copies `/in.txt` to
`/out/in.txt`, exits 1 if it says "fail"). `check` copies a
timeline's `/in.txt`; `strict` and `lenient` copy check's output on.

- `strict` takes `check` (a run as an input: its result is followed).
  When check fails, strict isn't executed: its status is 1 (skipped).
- `lenient` takes `last_ready(check)`: the tree check's last success
  left, without its result. A failure of check leaves that tree as it
  was, so lenient's result stands (status 0, not executed again).

Every output shows the last good tree (`one` while check fails). Plain
engine: every decision executes.
