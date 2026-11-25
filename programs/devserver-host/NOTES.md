# devserver-host

The dev-server scenario of `programs/devserver` (see its NOTES.md) on a
host directory: `programs/devserver/app`, shared read-only over 9P
(`purebin_host::Host`, `host_dir!`). Edit files there while it runs:

```bash
cargo xtask run devserver-host --accel
```

The server answers on http://127.0.0.1:8080/ on the Mac
(`s.net.forward_from_host(purebin_net::host_port!(8080))`; xtask fails
if it's taken, e.g. by a second instance; the VM can't connect out to
anything). The dashboard is on a free port xtask prints
(`s.dashboard.forward_from_host()`, `[xtask] dashboard (port 7000) →
http://127.0.0.1:61409/`):
what npm and the server read (and missed), why and when each restarted,
when npm last published, and `app` and the published `node_modules`,
live. Node and npm come from the Nix binary cache (nixpkgs'
`nodejs-slim_26`, pinned by store path), fetched by a restricted fetcher
(curl from the Nix store) on the first boot (~75 s to a running server with
`--accel`), and come from the action cache after that (~5 s). npm is a cached action: boot the same kernel again and it doesn't
run (`target/purebin-cache`); edit `package.json` back and forth and
each version installs once. Its output appears on stdout, restarts on the kernel log
(`[server] /app/lib/greet.js changed: restarting`). It runs until QEMU is
stopped (Ctrl-C). No `expected.txt`: not a test (`programs/devserver` is).
`node_modules` stays inside the VM.
