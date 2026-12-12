# many-nodes

A run of `hello` (`programs/hello-asm`'s binary, `bin/hello` links to
it; a tool without inputs) exits with 3; its status is observed through 300 nested nodes
(`purebin_run::graph::first_failure`), each waiting for the one below:
301 nodes the goal needs. The kernel prints the depth and exits with
the status.

What it checks: a pass of the scheduler walks every needed node, however
many (its list was a fixed table of 256: more panicked).
