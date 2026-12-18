# batched-asks

Kernel for asks sent together. Twenty nodes each ask the outside once and
wait for the answer, as the action cache's lookups do; a subsystem
answers whatever was asked when the devices are polled
(`Subsystem::poll`), counting the polls that answered something: rounds.
While asks are in flight, it keeps the kernel up (`keeps_alive`).

While no thread can run, the scheduler polls the kernel's goals again and
again (the wait for the graph: a step each) until nothing moves, a thread
can run, a thread's deadline comes, or 20 ms passed, and only then polls
the devices. So the twenty asks go in one round. Polling after every step
(as the kernel did) gives twenty: with 1633 runs answered from the
action cache, 4500 rounds of about 9 ms.

No program: the graph's nodes and the subsystem are the harness's.
