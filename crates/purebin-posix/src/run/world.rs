//! [`world`]: the state of the world outside the kernel, as an input.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use core::cell::OnceCell;

use crate::fs::{Kind, Tree, Var};
use purebin_graph::Node;

/// The world's state for this boot ([`world`]).
pub struct World {
    value: String,
    identity: Rc<str>,
}

impl World {
    /// Its value: the kernel argument `world`, or the boot time.
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// The state of the world outside the kernel, one value for the whole
/// kernel, as an input.
///
/// ```ignore
/// let master = git.resolve(URL, "master", purebin_posix::run::world()); // the remote's master, as of the world
/// ```
///
/// A run whose result depends on more than its files (where a remote's
/// branch points now) takes the world as an input: its value is part of
/// the run's key, so the same world gives the same answer, from the
/// action cache across kernels and boots, and the same run within one
/// boot. Its value is the kernel argument `world=<value>` if given
/// (`xtask run <program> world=...`: not part of the kernel image), else
/// the host's time when the kernel booted (UTC, to the second): by
/// default each boot sees the world as it is now, and passing an earlier
/// boot's value gives its answers back while the cache holds them. It's
/// fixed for the whole boot and logged when first used.
pub fn world() -> &'static World {
    static mut WORLD: OnceCell<&'static World> = OnceCell::new();
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    let cell = unsafe { &*core::ptr::addr_of!(WORLD) };
    cell.get_or_init(|| {
        let value = match purebin_machine::kernel_arg!("world", tracked) {
            Some(v) => {
                purebin_machine::klog!("world: {v} (given)");
                String::from(v)
            }
            None => {
                let boot = (crate::time::host_unix_ns() - purebin_machine::clock::uptime_ns()) / 1_000_000_000;
                let v = iso_utc(boot);
                purebin_machine::klog!("world: {v} (the boot time; reproduce with world={v})");
                v
            }
        };
        let identity = Rc::from(format!("world {value}"));
        Box::leak(Box::new(World { value, identity }))
    })
}

/// Always there.
impl Node for World {
    fn ready(&self) -> bool {
        true
    }
}

/// An empty tree, named by the world's value: a run depends on it as a
/// whole (what it read of it is nothing).
impl Var for World {
    fn tree(&self) -> Tree {
        Tree::empty()
    }
    fn kind(&self) -> Kind {
        Kind::Named(self.identity.clone())
    }
}

/// `secs` (since 1970, UTC) as `YYYY-MM-DDTHH:MM:SSZ`.
fn iso_utc(secs: u64) -> String {
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}
