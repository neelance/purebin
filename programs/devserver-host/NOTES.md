# devserver-host

The dev-server scenario of `programs/devserver` (see its NOTES.md) on a
host directory: `programs/devserver/app`, shared read-only over 9P
(`purebin_host::Host`, `host_dir!`). Edit files there while it runs:

```bash
cargo xtask run devserver-host
```

The server answers on port 8080, the dashboard on 7000 and the file
tree program on 7001 (`s.net.reachable_from_host(purebin_net::host_port!(8080))`,
`s.dashboard.reachable_from_host()`, `s.files.reachable_from_host()`);
xtask prints the URLs: the kernel has its own address through
vmnet-helper, named `devserver-host.local` while it runs
(`http://devserver-host.local:8080/`, `:7000/`, `:7001/`), so several
instances run side by side (the second is `devserver-host-2.local`). The
dashboard shows what npm and the server read (and missed), why and when
each restarted, and when npm last published; the file tree `app` and the
published `node_modules`, live. Node and npm come from the Nix binary cache (nixpkgs'
`nodejs-slim_26`, pinned by store path), fetched by a restricted fetcher
(curl from the Nix store) on the first boot (~75 s to a running server with
`--accel`), and come from the action cache after that (~5 s). npm is a tool's run with the action cache as its engine: boot the same
kernel again and it isn't executed (`target/purebin-cache`); edit `package.json` back and forth and
each version installs once. Its output appears on stdout, restarts on the kernel log
(`[server] /app/lib/greet.js changed: restarting`). It runs until QEMU is
stopped (Ctrl-C). No `expected.txt`: not a test (`programs/devserver` is).
`node_modules` stays inside the VM.

npm may install packages the lockfile doesn't pin
(`devserver::Lockfile::Unpinned("2026-11-26")`: `npm install --no-save`):
their metadata comes from a snapshot of the registry, frozen when first
fetched under that label (`node.npm_registry(Some(label))`), so the versions
stay the same until the label changes. Add a dependency to
`package.json` alone and it installs; the lockfile isn't rewritten.
`Lockfile::Complete` is `npm ci`: only what the lockfile pins.
