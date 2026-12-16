# cancel-run

Three runs of the tool "join" (`bin/join`, from `user/join.rs`: reads
`/src/a.txt`, says so on stderr, sleeps 500 ms, reads `/src/b.txt`,
writes both to `/out.txt`), two on a `Source` of their own, one on a
fixed tree and a value. A goal
of the harness (`EditWhileRunning`) edits each while that
run's first execution sleeps (it has said "read a"): the idle core with
the idle duty takes the scheduler's steps while the execution is in
flight.

- `a.txt` edited (it read it): the execution is cancelled (its program
  aborted, nothing stored, the engine's claim ended) and the run executes
  again on the new source: `a2 b1`, 2 executions, 1 cancelled.
- `b.txt` edited (not read yet): the execution goes on. It reads `b.txt`
  from the source it started with (`b1`), so its result doesn't hold for
  the source as it is; the run executes again once it ended: `a1 b2`, 2
  executions, none cancelled.
- A value the run depends on changed (`Tool::depends_on`, `Setting` in
  the harness): the execution is cancelled and the run executes again,
  though no file changed: `a1 b1`, 2 executions, 1 cancelled.

The plain engine (no cache): every decision executes.

The harness also notes `Run::execution_ready` (what `Net::serving`
asks of a server's run) right before and after each edit: true, then
false once a file the execution read changed; still true after an edit
of a file it hasn't read.
