# stuck-rule

`programs/stuck`'s binary (`bin/stuck` links to it) run by a rule
(`rerun::when_changed`) over a mounted `Source`: the rule's status is the
kernel's exit code. The program deadlocks on purpose (it reads from a
pipe whose write end it holds), so the rule's run never ends.

What it checks: the kernel reports the deadlock and exits with 103
(`expected_exit`). A rule used to say it waited for something outside the
kernel whenever it was needed (`waits_outside`: its inputs might change),
so a stuck kernel with a rule spun forever. Now a node says how it waits
from its `advance` (`Step::WaitsOutside`), and a rule waiting for its
program's thread says `Waits`; only a host directory (it can change from
outside) or an aborted run's retry keep the kernel up.
