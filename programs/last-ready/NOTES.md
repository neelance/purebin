# last-ready

Three runs of the tool "copy" (`user/copy.rs`: copies `/in.txt` to
`/in.txt`, exits 1 if it says "fail"). `check` copies a
source's `/in.txt`; `strict` and `lenient` copy check's output on.

- `strict` takes `check` (its output, ready only after a success). When
  check fails, strict waits: its status is unknown (`None`) and it isn't
  executed, until a new input makes check succeed.
- `lenient` takes `last_ready(check.output())`: the last value check's
  output had while ready. A failure of check leaves it as it was, so
  lenient's result stands (status 0, not executed again).

The exit code is `first_failure(&[check, strict, lenient])`: known once
all three succeeded, or once one failed and those before it are known
(check is first: the step where check fails doesn't wait for strict). Every output shows the last good tree
(`one` while check fails). Plain engine: every decision executes.
