# exec-empty

Kernel for `bin/pid`, started three times from one empty process
(`Program::empty`): a process with its syscall table set up but no
binary loaded and no threads, frozen from the start. Each
`Stopped::exec` is a process in a fork of its domain that loads the
binary and runs it; it exits with its pid. What it checks:

- Each keeps the empty process's pid (1), also two at once: their
  domains are forks of the frozen one, whose ids are its own.
- A third after the first two were released reuses their slots and
  images.

## Shortcuts taken

- `ioctl` always fails with `ENOTTY` (stdout is never a terminal).
