# devserver-host

The dev-server scenario of `programs/devserver` (see its NOTES.md) on a
host directory: `programs/devserver/app`, shared read-only over 9P
(`purebin_host::Host`, `host_dir!`). Edit files there while it runs:

```bash
cargo xtask run devserver-host --accel
```

The server answers on port 8080, the dashboard on 7000 and the file
tree program on 7001 (`s.net.forward_from_host(purebin_net::host_port!(8080))`,
`s.dashboard.forward_from_host()`, `s.files.forward_from_host()`);
xtask prints the URLs. With vmnet-helper installed, the kernel has its
own address (`http://10.77.1.2:8080/`, `:7000/`, `:7001/`), so several
instances run side by side; otherwise 8080 is forwarded from 127.0.0.1
(xtask fails if it's taken) and the other two from free ports (then the
dashboard's link to the file tree points at the wrong port). The
dashboard shows what npm and the server read (and missed), why and when
each restarted, and when npm last published; the file tree `app` and the
published `node_modules`, live. Node and npm come from the Nix binary cache (nixpkgs'
`nodejs-slim_26`, pinned by store path), fetched by a restricted fetcher
(curl from the Nix store) on the first boot (~75 s to a running server with
`--accel`), and come from the action cache after that (~5 s). npm is a cached action: boot the same kernel again and it doesn't
run (`target/purebin-cache`); edit `package.json` back and forth and
each version installs once. Its output appears on stdout, restarts on the kernel log
(`[server] /app/lib/greet.js changed: restarting`). It runs until QEMU is
stopped (Ctrl-C). No `expected.txt`: not a test (`programs/devserver` is).
`node_modules` stays inside the VM.
