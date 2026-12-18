# stuck-after-wait

What it checks: a node that waits with nothing in flight anywhere
doesn't keep the kernel up. A node can't say that something outside
will move it; only the work in flight where its answer comes from keeps
the kernel up (a subsystem's `keeps_alive`: the action cache's lookups,
DNS, a run's retry), so a wait nothing will answer is a deadlock.

How: setup's `async` block waits for a node that is never ready and
says it waits, as a download would whose answer nothing is fetching.
No thread can run and no subsystem has work in flight: the kernel
reports the deadlock and exits with 103 (`expected_exit`).
