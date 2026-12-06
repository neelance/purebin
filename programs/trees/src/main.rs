//! Kernel for `purebin_posix::fs::Tree` and `Var`: updates leave the old tree as it
//! was and share what they didn't touch, hashes follow contents, a
//! program reads a tree mounted read-only, and a variable edited during a
//! run doesn't change what that run sees. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Files, Source, Tree, Var};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let t1 = Tree::empty()
        .file("/src/a.txt", b"alpha\n")
        .file("/doc/readme", b"read me\n");
    let t2 = t1
        .file("/src/b.txt", b"beta\n")
        .symlink("/link", b"src/a.txt");
    println!(
        "t1 unchanged by t2's file: {}",
        t1.get("/src/b.txt").is_none()
    );
    println!("t2 shares /doc with t1: {}", t2.same_node(&t1, "/doc"));
    println!("t2 has its own /src: {}", !t2.same_node(&t1, "/src"));
    let t3 = Tree::empty()
        .symlink("/link", b"src/a.txt")
        .file("/src/b.txt", b"beta\n")
        .file("/doc/readme", b"read me\n")
        .file("/src/a.txt", b"alpha\n");
    println!(
        "built in another order, same hash: {}",
        t2.hash() == t3.hash()
    );
    println!("t1 and t2 hash differently: {}", t1.hash() != t2.hash());
    println!(
        "t2 without b.txt hashes as t1: {}",
        t2.remove("/src/b.txt").remove("/link").hash() == t1.hash()
    );
    let view: &'static purebin_posix::fs::TreeFs =
        alloc::boxed::Box::leak(alloc::boxed::Box::new(t2.view()));
    println!(
        "t2's view, read back, hashes as t2: {}",
        Tree::from_fs(view).hash() == t2.hash()
    );
    // Overlaid: directories in both overlaid, anything else in both the upper's.
    let upper = Tree::empty()
        .file("/src/a.txt", b"ALPHA\n")
        .file("/src/c.txt", b"gamma\n")
        .file("/doc", b"a file now\n");
    let o = t2.overlay(&upper);
    println!(
        "t2 overlaid: {:?}, /src/a.txt the upper's: {}, /doc a file: {}",
        o.files(),
        o.read("/src/a.txt").as_deref() == Some(&b"ALPHA\n"[..]),
        o.read("/doc").is_some()
    );
    println!(
        "overlaid with nothing, hashes as t2: {}",
        t2.overlay(&Tree::empty()).hash() == t2.hash()
    );
    // The tree at a path, whatever is there; identities.
    let (dir, file, none) = (t2.at("/src"), t2.at("/src/b.txt"), t2.at("/src/x"));
    println!(
        "at /src: {:?}; at /src/b.txt: {:?}; at /src/x: nothing {}",
        dir.files(),
        file.read("")
            .as_deref()
            .map(|b| core::str::from_utf8(b).unwrap_or("?")),
        none.get("").is_none()
    );
    println!(
        "nothing hashes apart from an empty directory: {}",
        none.hash() != Tree::empty().hash()
    );
    println!(
        "identity: sha256 of the hash {}; a named tree's at a path: {}",
        t2.identity() == alloc::format!("sha256:{}", purebin_machine::hash::hex(&t2.hash())),
        t2.clone().named("store/abc-x").at("/bin/x").identity()
    );

    // An overlay's identity: of its two trees'; at a path, by the upper tree there.
    let id = |t: Tree| t.identity();
    println!(
        "overlay: {}, over an empty directory itself: {}",
        o.identity().starts_with("overlay:"),
        id(t2.overlay(&Tree::empty())) == id(t2.clone())
    );
    println!(
        "at /doc the upper's: {}, at /link the lower's: {}, at /src both overlaid: {}, at /doc/readme hidden: {}",
        id(o.at("/doc")) == id(upper.at("/doc")),
        id(o.at("/link")) == id(t2.at("/link")),
        id(o.at("/src")) == id(t2.at("/src").overlay(&upper.at("/src"))),
        o.at("/doc/readme").get("").is_none()
    );
    let store = Tree::empty().named("store/abc-x");
    println!(
        "over a named tree, where the upper has nothing: {}",
        id(store.overlay(&upper).at("/bin/x"))
    );

    // A tree whose contents come later (an action cache's): the tree at a
    // path of it and an overlay over it come later too, the same values
    // until then; here, they are what they'd have been.
    let late = alloc::rc::Rc::new(Late(core::cell::Cell::new(false), t2.clone()));
    let t = Tree::stored(t2.hash(), late.clone());
    let (src, over) = (t.at("/src"), t.overlay(&upper));
    println!(
        "to come: /src nothing yet {}, the same value again {}, still to come: {}",
        src.get("").is_none(),
        src.is(&t.at("/src")),
        t.here().is_err()
    );
    late.0.set(true);
    println!(
        "here: {}, /src as t2's {}, the overlay as t2's {}, identity too {}",
        over.here().is_ok(),
        src.hash() == t2.at("/src").hash(),
        over.hash() == o.hash(),
        over.identity() == o.identity()
    );

    // `user/show.c`: prints files of /data, then /src/a.txt twice.
    let p = k.process(purebin_machine::include_aligned!("../bin/show"), &["show"]);
    let fds = purebin_posix::fd::Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/data", t2.clone());
    // A file and nothing, mounted: a file at the path, and no path.
    files.mount("/one.txt", file);
    files.mount("/none", none);
    // A variable: the run is given its tree as the run starts.
    let src = Source::new();
    src.file("/a.txt", b"one\n");
    files.mount("/src", src);
    // Between the run's two reads of /src/a.txt: a new tree.
    let edit = move |_ctx: &mut purebin_machine::syscall::Ctx<'_>,
                     _args: [u64; 6]|
          -> purebin_machine::syscall::SysResult {
        src.file("/a.txt", b"two\n");
        println!(
            "-- /src/a.txt edited: the source now says {}",
            src.tree()
                .read("/a.txt")
                .as_deref()
                .map_or("?", |d| core::str::from_utf8(d).unwrap_or("?"))
                .trim_end()
        );
        Err(purebin_machine::syscall::Errno::ENOENT)
    };
    c_syscalls(p, fds, files);
    purebin_machine::syscalls!(p, {
        UNLINKAT          => edit,
    });
    k.exit_code(p);
}

/// Contents that come once the harness says so.
struct Late(core::cell::Cell<bool>, Tree);

impl purebin_posix::fs::Load for Late {
    fn load(&self) -> Result<Tree, Option<u64>> {
        if self.0.get() {
            Ok(self.1.clone())
        } else {
            Err(Some(1))
        }
    }
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(
    p: &purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
