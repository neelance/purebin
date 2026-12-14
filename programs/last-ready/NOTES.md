# last-ready

Three runs of the tool "copy" (`user/copy.rs`: copies `/in.txt` to
`/in.txt`, exits 1 if it says "fail"). `check` copies a
source's `/in.txt`; `strict` and `lenient` copy check's output on.

- `strict` takes `check` (its output, ready only after a success). When
  check fails, strict is behind the failure: it isn't executed, and its
  status is 105 (`run.status()`: `exit 105 (behind a failure)`), until a
  new input makes check succeed.
- `lenient` takes `last_ready(check.output())`: the last value check's
  output had while ready. A failure of check leaves it as it was, so
  lenient's result stands (status 0, not executed again).

The exit code is `first_failure(&[check, strict, lenient])`: known once
all three have codes, the first failure in that order. When check fails,
strict's code (105, behind it) is known at once, and lenient's stands.
Every output shows the last good tree (`one` while check fails). Plain
engine: every decision executes.
