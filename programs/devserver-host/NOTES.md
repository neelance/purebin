# devserver-host

The dev-server scenario of `programs/devserver` (see its NOTES.md) on a
host directory: `programs/devserver/app`, shared read-only over 9P
(`sys::fs::Host`, `host_dir!`). Edit files there while it runs:

```bash
cargo xtask run devserver-host --accel
```

The server listens on port 8080 inside the VM (not reachable from the
Mac yet: that needs the network device). Its output appears on stdout, restarts on the kernel log
(`[server] /app/lib/greet.js changed: restarting`). It runs until QEMU is
stopped (Ctrl-C). No `expected.txt`: not a test (`programs/devserver` is).
`node_modules` stays inside the VM.
