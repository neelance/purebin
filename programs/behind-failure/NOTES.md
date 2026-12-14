# behind-failure

A program behind a failed run. The tool "fail" (`user/fail.rs`) writes
`/made.txt` and exits 2; the tool `show` (`user/show.rs`) mounts
that run's output at `/made` and would print it. A run's output is ready
only after a success (`Run::output`), so `show`'s run is behind a failure
(`Node::failed`, computed from its input): it never executes, and its
status, the kernel's exit code, is 105 (`Failure::BEHIND_FAILURE`), telling
it apart from a deadlock (103). The kernel names what failed first
(`Node::why_failed`: "`fail` (fail) failed (exit 2)"). It uses the action
cache: its proxy, a helper process (`Process::helper`), waits for the
host for as long as the kernel runs, which mustn't keep the kernel from
exiting.

A harness that wants the failure's own status as its exit code says so:
`first_failure(&[made, p])`.

Before that wait, the harness checks how codes combine
(`purebin_run::first_failure`), with more runs: `fail 0` (ok), `fail 3`
(the tool exits with its argument) and a run whose code is never known,
`programs/stuck`'s binary (it reads from a pipe whose write end it
holds). The first failure in the given order (`made, shown`: exit 2;
`shown, made`: 105, the code of a run behind a failure), ok only
if every code is, and known only once every code is, so
`first_failure(&[three, stuck])` doesn't answer: raced against a wait
for `made` alone, the latter answers first and the former is dropped.
`shown`'s status (`Run::status`) is that 105 too: behind a failure, it
won't run. Printed with `purebin_run::shown`.

`expected_log` pins the stop's report: it names `fail`, what failed. The
wait that answered 105 ended its goal, so the report uses what the wait
kept when it answered (`graph::behind`), not the goals left at exit.

The binaries are built by xtask from `user/*.rs` (rustc).
