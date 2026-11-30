# last-ready

Three runs of the tool "copy" (`user/copy.c`: copies `/in.txt` to
`/out/in.txt`, exits 1 if it says "fail"). `check` copies a
timeline's `/in.txt`; `strict` and `lenient` copy check's output on.

- `strict` takes `check` (its output, ready only after a success). When
  check fails, strict waits: its status is unknown (`None`) and it isn't
  executed, until a new input makes check succeed.
- `lenient` takes `last_ready(check.output())`: the last value check's
  output had while ready. A failure of check leaves it as it was, so
  lenient's result stands (status 0, not executed again).

The exit code is `first_failure(&[check, strict, lenient])`: known once
all three succeeded, or as soon as one failed (the step where check
fails doesn't wait for strict). Every output shows the last good tree
(`one` while check fails). Plain engine: every decision executes.
