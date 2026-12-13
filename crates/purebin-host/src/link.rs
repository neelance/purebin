//! The kernel's end of the channel to xtask, which serves the host
//! directories (`xtask/src/host_tree.rs`): a virtio console port (QEMU's
//! `virtconsole` on a `virtio-serial-device`), whose other end is a Unix
//! socket xtask listens on.
//!
//! Both ways go frames: a `u32` length of what follows, a kind (`u8`), a
//! request's id (`u32`, 0 for what xtask sends unasked) and a body, numbers
//! little-endian. The kernel asks:
//!
//! - [`LIST`] with a directory's hash: xtask answers [`LISTING`], its
//!   listing (the format `host_tree.rs` describes), or [`NONE`].
//! - [`GET`] with a file's SHA-256, then a host directory's tag (a length
//!   byte, the tag) and the file's path in it: [`BYTES`], the file's
//!   contents, or [`NONE`] if it doesn't have that hash any more.
//!
//! xtask sends [`ROOT`] for each directory when the kernel connects and
//! whenever it hashed a new tree of it: the tag (a length byte, the tag)
//! and the root's hash, after the listings it needs. Several requests may
//! be out at once; answers come in any order.
//!
//! The port is driven by polling, like the other devices: several receive
//! buffers stay with the device, so an answer comes in while the kernel
//! does other work, and [`Link::poll`] picks it up and wakes the threads
//! waiting for it. Sending waits for the device to take the frame, which
//! QEMU does at once.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::task::Waker;

use purebin_machine::virtio::Hal;
use purebin_machine::{clock, thread, virtio};
use virtio_drivers::queue::VirtQueue;
use virtio_drivers::transport::mmio::MmioTransport;
use virtio_drivers::transport::{DeviceType, Transport};

/// A directory's listing, by its hash.
pub(crate) const LIST: u8 = 1;
/// A file's contents, by its hash and where it is.
pub(crate) const GET: u8 = 2;
/// Answers: a listing.
const LISTING: u8 = 1;
/// A file's contents.
const BYTES: u8 = 2;
/// A directory's new root (unasked).
const ROOT: u8 = 3;
/// There is none.
const NONE: u8 = 4;

/// Receive buffers kept with the device, and their size.
const RX_BUFFERS: usize = 8;
const RX_SIZE: usize = 64 << 10;
/// Each queue's descriptors.
const QUEUE: usize = 16;
/// Port 0's queues.
const RECEIVE_Q: u16 = 0;
const TRANSMIT_Q: u16 = 1;

/// How long (ns) a request waited for synchronously may take before the
/// channel is taken to be gone.
const WAIT_NS: u64 = 30_000_000_000;

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Features: u64 {
        const VERSION_1 = 1 << 32;
    }
}

/// The console port.
struct Port {
    transport: MmioTransport<'static>,
    rx: VirtQueue<Hal, QUEUE>,
    tx: VirtQueue<Hal, QUEUE>,
    /// The receive buffers and, while the device has one, its token.
    buffers: Vec<(Box<[u8; RX_SIZE]>, Option<u16>)>,
}

impl Port {
    fn open() -> Option<Port> {
        let slot = virtio::devices(DeviceType::Console).next()?;
        let mut transport = slot.transport();
        transport.begin_init(Features::VERSION_1);
        let rx = VirtQueue::new(&mut transport, RECEIVE_Q, false, false).ok()?;
        let tx = VirtQueue::new(&mut transport, TRANSMIT_Q, false, false).ok()?;
        transport.finish_init();
        let mut port = Port {
            transport,
            rx,
            tx,
            buffers: (0..RX_BUFFERS)
                .map(|_| (Box::new([0; RX_SIZE]), None))
                .collect(),
        };
        for i in 0..RX_BUFFERS {
            port.give(i);
        }
        Some(port)
    }

    /// Gives receive buffer `i` to the device.
    fn give(&mut self, i: usize) {
        let (buf, token) = &mut self.buffers[i];
        // SAFETY: the buffer is boxed and kept, untouched, until `take`
        // pops it with this token.
        *token = Some(
            unsafe { self.rx.add(&[], &mut [buf.as_mut_slice()]) }
                .expect("host channel: a receive buffer"),
        );
        if self.rx.should_notify() {
            self.transport.notify(RECEIVE_Q);
        }
    }

    /// What the device wrote into the next filled buffer, if any; the
    /// buffer goes back to it.
    fn take(&mut self, into: &mut Vec<u8>) -> bool {
        let Some(token) = self.rx.peek_used() else {
            return false;
        };
        let i = self
            .buffers
            .iter()
            .position(|(_, t)| *t == Some(token))
            .expect("host channel: a buffer the device returned");
        let (buf, t) = &mut self.buffers[i];
        // SAFETY: the buffer `add` was given with this token.
        let n = unsafe { self.rx.pop_used(token, &[], &mut [buf.as_mut_slice()]) }
            .expect("host channel: a used buffer") as usize;
        *t = None;
        into.extend_from_slice(&buf[..n]);
        self.give(i);
        true
    }

    fn send(&mut self, frame: &[u8]) {
        self.tx
            .add_notify_wait_pop(&[frame], &mut [], &mut self.transport)
            .expect("host channel: sending");
    }
}

/// The channel: requests out, answers in.
pub(crate) struct Link {
    port: Port,
    /// Received bytes not yet a whole frame.
    stream: Vec<u8>,
    next: u32,
    /// Requests out, each with the key their waiting threads are woken
    /// with (0: one waited for here).
    out: BTreeMap<u32, u64>,
    /// Wakers of requests' answers ([`wake_on`](Self::wake_on)).
    wakers: BTreeMap<u32, Waker>,
    /// Answers not yet taken: the body, or `None` for [`NONE`].
    answers: BTreeMap<u32, Option<Vec<u8>>>,
    /// Each directory's last root, by tag.
    roots: BTreeMap<Vec<u8>, [u8; 32]>,
}

struct Slot(Cell<Option<&'static RefCell<Link>>>);

// SAFETY: the kernel lock: the host directories are used only under it.
unsafe impl Sync for Slot {}

static LINK: Slot = Slot(Cell::new(None));

/// The channel, opened on first use. Panics if there is none: the kernel
/// wasn't started by xtask.
pub(crate) fn link() -> &'static RefCell<Link> {
    if let Some(l) = LINK.0.get() {
        return l;
    }
    let port =
        Port::open().expect("host directories: no channel to xtask (run the kernel with xtask)");
    let l: &'static RefCell<Link> = Box::leak(Box::new(RefCell::new(Link {
        port,
        stream: Vec::new(),
        next: 1,
        out: BTreeMap::new(),
        wakers: BTreeMap::new(),
        answers: BTreeMap::new(),
        roots: BTreeMap::new(),
    })));
    LINK.0.set(Some(l));
    l
}

impl Link {
    /// Sends request `kind` with `body`; its answer wakes `key` (0: none).
    /// Returns its id.
    pub(crate) fn ask(&mut self, kind: u8, body: &[&[u8]], key: u64) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        let len: usize = body.iter().map(|b| b.len()).sum();
        let mut frame = Vec::with_capacity(9 + len);
        frame.extend_from_slice(&((5 + len) as u32).to_le_bytes());
        frame.push(kind);
        frame.extend_from_slice(&id.to_le_bytes());
        for b in body {
            frame.extend_from_slice(b);
        }
        self.out.insert(id, key);
        self.port.send(&frame);
        id
    }

    /// Takes in what the device received: answers are kept for their
    /// requests (whose threads wake), roots replace the last ones. True if
    /// anything came.
    pub(crate) fn poll(&mut self) -> bool {
        let mut came = false;
        while self.port.take(&mut self.stream) {
            came = true;
        }
        let mut at = 0;
        while let Some(head) = self.stream.get(at..at + 4) {
            let len = u32::from_le_bytes(head.try_into().unwrap()) as usize;
            let Some(f) = self.stream.get(at + 4..at + 4 + len) else {
                break;
            };
            at += 4 + len;
            if f.len() < 5 {
                continue;
            }
            let (kind, id, body) = (
                f[0],
                u32::from_le_bytes(f[1..5].try_into().unwrap()),
                &f[5..],
            );
            match kind {
                ROOT => {
                    let n = body.first().copied().unwrap_or(0) as usize;
                    if let (Some(tag), Some(root)) =
                        (body.get(1..1 + n), body.get(1 + n..1 + n + 32))
                    {
                        self.roots.insert(tag.to_vec(), root.try_into().unwrap());
                    }
                }
                LISTING | BYTES | NONE => {
                    let Some(key) = self.out.remove(&id) else {
                        continue;
                    };
                    self.answers
                        .insert(id, (kind != NONE).then(|| body.to_vec()));
                    if key != 0 {
                        thread::wake(key, usize::MAX);
                    }
                    if let Some(w) = self.wakers.remove(&id) {
                        w.wake();
                    }
                }
                _ => {}
            }
        }
        self.stream.drain(..at);
        came
    }

    /// Request `id`'s answer wakes `waker` (the last one given), as well as
    /// its key.
    pub(crate) fn wake_on(&mut self, id: u32, waker: &Waker) {
        if self.out.contains_key(&id) {
            self.wakers.insert(id, waker.clone());
        }
    }

    /// Request `id`'s answer, if it came: `Some(None)` if xtask had none.
    pub(crate) fn answer(&mut self, id: u32) -> Option<Option<Vec<u8>>> {
        self.answers.remove(&id)
    }

    /// Waits for request `id`'s answer, polling. `None` if xtask had none,
    /// or none came.
    pub(crate) fn wait(&mut self, id: u32) -> Option<Vec<u8>> {
        let since = clock::uptime_ns();
        loop {
            self.poll();
            if let Some(a) = self.answer(id) {
                return a;
            }
            if clock::uptime_ns() > since + WAIT_NS {
                purebin_machine::klog!("host directories: no answer from xtask");
                return None;
            }
            core::hint::spin_loop();
        }
    }

    /// Directory `tag`'s last root, if one came.
    pub(crate) fn root(&self, tag: &[u8]) -> Option<[u8; 32]> {
        self.roots.get(tag).copied()
    }

    /// Waits for directory `tag`'s first root.
    pub(crate) fn first_root(&mut self, tag: &[u8]) -> Option<[u8; 32]> {
        let since = clock::uptime_ns();
        loop {
            self.poll();
            if let Some(r) = self.root(tag) {
                return Some(r);
            }
            if clock::uptime_ns() > since + WAIT_NS {
                return None;
            }
            core::hint::spin_loop();
        }
    }
}
