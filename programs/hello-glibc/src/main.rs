//! Kernel for `hello-glibc`: a dynamically linked C program. The kernel
//! loads glibc's dynamic loader (named in the program's `PT_INTERP`), which
//! loads the shared libraries from the in-memory files. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;

/// nixpkgs' glibc, from Hydra's `nixpkgs:unstable:glibc.aarch64-linux`
/// (build 354492199): its loader and libraries.
const GLIBC: &str = "/nix/store/kv7zvami754wva4ddszyy5p5dnzxa9jd-glibc-2.44-57";

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    // Files: glibc from the Nix store (its closure at /nix/store, where
    // its loader looks for the libraries), and its lib/ at /lib, where the
    // program's PT_INTERP names the loader. Inputs of a tool's run: it
    // executes once they're here.
    let net = purebin_net::Net::new();
    let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
    let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
    let glibc = downloads.nix().closure(GLIBC);
    let tool = purebin_run::Tool::new(
        k,
        "/bin/hello-glibc",
        &["/nix/store", "/lib"],
        move |p, fds, files| {
            // The dynamic loader: open, read and map each library.
            purebin_posix::fs::glibc(p, fds, files);
            purebin_machine::syscalls!(p, {
                // glibc's startup.
                GETRANDOM       => purebin_posix::random::getrandom_deterministic,
            });
        },
    )
    .files(
        "/bin",
        purebin_posix::fs::Tree::empty().file(
            "/hello-glibc",
            purebin_machine::include_aligned!("../bin/hello-glibc"),
        ),
    );
    tool.env(&["GREETING=hi there"]);
    let run = tool.run(
        &["one", "two words"],
        &[glibc.store().into(), glibc.tree("lib").into()],
    );
    k.exit_code(purebin_run::evaluate(run));
}
