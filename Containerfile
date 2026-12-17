# A Linux host for purebin: what xtask needs, on Fedora. On arm64 with
# /dev/kvm the kernels run under KVM; elsewhere QEMU emulates.
#
#   podman build -t purebin-linux .
#   podman run --rm --init --device /dev/kvm -v "$PWD":/src:ro purebin-linux \
#       sh -c 'git clone -q /src /work && cd /work && cargo xtask test'
#
# The container works on a clone (committed work only): its builds don't
# touch the checkout's target/, which holds the host's own. Leave out
# --device /dev/kvm where there is none. On a Mac, Podman's machine is the
# Linux host, with KVM if it's nested (Apple M3 or later):
#
#   podman machine init --provider libkrun purebin-linux
#   podman machine start purebin-linux
#   podman --connection purebin-linux build ...
#
# A kernel takes 24 GiB of RAM; QEMU allocates only what it touches.

FROM registry.fedoraproject.org/fedora:45

# QEMU, gvproxy (gvisor-tap-vsock), git, a C linker for Rust's host
# builds (xtask), and clang for C in the binaries' dependencies.
RUN dnf install -y -q qemu-system-aarch64-core gvisor-tap-vsock git gcc clang \
    && dnf clean all \
    && git config --system --add safe.directory '*'

# bazel-remote, the action cache: its release binary, pinned by hash.
ARG BAZEL_REMOTE=2.6.4
RUN case "$(uname -m)" in \
        aarch64) arch=arm64 sum=295e54fd58841211b00fb204cafc13affc6a13d8946a4520c0ecdce22626ef93 ;; \
        x86_64) arch=amd64 sum=6a6b64666c2238ec6b49b7b29f5e41e4149de09417a0028897c9bffe40376876 ;; \
    esac \
    && curl -sSfL -o /usr/local/bin/bazel-remote \
        "https://github.com/buchgr/bazel-remote/releases/download/v$BAZEL_REMOTE/bazel-remote-$BAZEL_REMOTE-linux-$arch" \
    && echo "$sum  /usr/local/bin/bazel-remote" | sha256sum -c - \
    && chmod 755 /usr/local/bin/bazel-remote

# rustup, and the toolchain rust-toolchain.toml names (with its targets
# and llvm-tools), so a run doesn't fetch it.
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
RUN curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none
COPY rust-toolchain.toml /tmp/toolchain/
RUN cd /tmp/toolchain && rustup toolchain install && rm -r /tmp/toolchain
