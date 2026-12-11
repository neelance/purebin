//! The architecture kernels are built for and booted on: the host's, or
//! `--arch=<name>`. Each program's binaries are built for it (`bin/<name>.<arch>`,
//! `user_bins.rs`), the kernel for its bare-metal target, and QEMU emulates
//! it unless the host's hypervisor runs it.

use std::sync::OnceLock;

/// An architecture purebin's kernels can be built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Arch {
    Aarch64,
    X86_64,
}

impl Arch {
    pub(crate) const ALL: [Arch; 2] = [Arch::Aarch64, Arch::X86_64];

    /// The host's: the default.
    pub(crate) fn host() -> Arch {
        if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else {
            Arch::Aarch64
        }
    }

    /// Its name, as Rust's `target_arch` and Linux's `uname -m` say it.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64",
            Arch::X86_64 => "x86_64",
        }
    }

    pub(crate) fn parse(name: &str) -> Option<Arch> {
        Arch::ALL.into_iter().find(|a| a.name() == name)
    }

    /// The kernel's target: bare metal, without FP registers where Rust
    /// offers that (AArch64; the x86_64 one never uses SSE).
    pub(crate) fn kernel_target(self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64-unknown-none-softfloat",
            Arch::X86_64 => "x86_64-unknown-none",
        }
    }

    /// The target programs' binaries are built for: static, musl.
    pub(crate) fn musl_target(self) -> &'static str {
        match self {
            Arch::Aarch64 => "aarch64-unknown-linux-musl",
            Arch::X86_64 => "x86_64-unknown-linux-musl",
        }
    }
}

static CHOSEN: OnceLock<Arch> = OnceLock::new();

/// Chooses the architecture, once, before anything is built.
pub(crate) fn choose(arch: Arch) {
    CHOSEN.set(arch).expect("the architecture is chosen once");
}

/// The chosen architecture (the host's if none was).
pub(crate) fn arch() -> Arch {
    *CHOSEN.get_or_init(Arch::host)
}
