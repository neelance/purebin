# parallel

Kernel for `bin/parallel` (musl pthreads, `user/parallel.rs`): a
process's threads on several cores at once.

- **Ping-pong.** Two threads pass a turn back and forth 20,000 times by
  spinning on a shared word, without syscalls. That finishes only if they
  run at the same time: taking turns on one core, each pass would wait
  for the timer to end the spinning thread's 10 ms slice (minutes in all,
  past the test's timeout).
- **Faults at once.** Eight threads start together and write a word of
  their own in each page of
  - 4,096 fresh demand-zero pages: they fault on the same pages at once,
    and a fault that finds the page mapped by another thread retries
    (`mmu::fault_in`) instead of mapping it again over the other's write;
  - the binary's initialized data (64 pages shared with the kernel image
    until written): the first write to each copies it, the others find
    the copy (`mmu::copy_on_write`);
  - 200 mappings of their own each, written, read back and unmapped, while
    the other threads run the same address space (unmapping invalidates
    their TLBs before freeing the frames).

  The main thread then checks every page holds every thread's word.
- **A huge buffer.** `writev` of 2^60 bytes is `EFAULT` at once: the
  range is checked page by page as it's prepared, stopping at the first
  page that isn't there (`mmu::user_range`), not walked whole.

## Shortcuts taken

- `mprotect` does nothing (all pages are read/write/execute), so
  pthread's guard pages aren't enforced; no signal is delivered.

## Where the binary comes from

`user/parallel.rs`, built by xtask with rustc when it changed (`bin/`
isn't in the repository).
