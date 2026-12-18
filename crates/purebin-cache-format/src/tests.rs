use std::collections::BTreeMap;
use std::{format, vec};

use sha2::{Digest, Sha256};

use super::*;

fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Blobs by hash, as the cache stores them.
#[derive(Default)]
struct Store(BTreeMap<Vec<u8>, Vec<u8>>);

impl Store {
    fn put(&mut self, data: Vec<u8>) -> Ref {
        let r = Ref::of(&data, &sha);
        self.0.insert(r.hash.clone(), data);
        r
    }

    fn get(&self, r: &Ref) -> Poll<Option<Rc<Vec<u8>>>> {
        Poll::Ready(self.0.get(&r.hash).map(|d| Rc::new(d.clone())))
    }
}

/// A file entry of `bytes`.
fn file(path: &str, bytes: &[u8]) -> (Vec<u8>, Entry) {
    let entry = Entry::File {
        sha: sha(bytes),
        size: bytes.len(),
    };
    (path.as_bytes().to_vec(), entry)
}

/// The manifest lines of `entries`, their packs stored in `store` from
/// `contents` (the files' bytes by path).
fn lines_of(
    entries: &[(Vec<u8>, Entry)],
    contents: &BTreeMap<Vec<u8>, Vec<u8>>,
    store: &mut Store,
) -> Vec<Vec<u8>> {
    tree_lines(entries, &mut |members| {
        let bytes: Vec<u8> = members
            .iter()
            .flat_map(|&i| contents[&entries[i].0].clone())
            .collect();
        store.put(bytes)
    })
}

/// `count` files `dir/f<n>`, each `size` bytes, different from the
/// others'.
fn files(count: usize, size: usize) -> Vec<(String, Vec<u8>)> {
    (0..count)
        .map(|n| {
            let mut bytes = format!("{n:08}").into_bytes();
            bytes.resize(size, b'.');
            (format!("dir/f{n:05}"), bytes)
        })
        .collect()
}

fn texts(lines: &[Vec<u8>]) -> Vec<String> {
    lines
        .iter()
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect()
}

#[test]
fn a_reference_is_its_hash_and_size() {
    let r = Ref::of(b"hello\n", &sha);
    assert_eq!(
        r.text(),
        b"5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 6"
    );
    assert_eq!(Ref::parse(&r.text()), Some(r.clone()));
    assert_eq!(r.path(), [&b"cas/"[..], &r.hash].concat());
    assert_eq!(unhex(&r.hash), Some(sha(b"hello\n")));
    // Uppercase, short, or without a size: not a reference.
    let upper = r.text().to_ascii_uppercase();
    for bad in [&upper[..], &r.text()[1..], &r.hash[..], b"x 1"] {
        assert_eq!(Ref::parse(bad), None, "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn every_kind_of_line_reads_back_as_written() {
    let (a, b) = (Ref::of(b"a", &sha), Ref::of(b"b", &sha));
    let lines = [
        Line::Dir { path: b"src" },
        Line::Link {
            target: b"../lib",
            path: b"src/lib",
        },
        Line::File {
            blob: a.clone(),
            path: b"src/big\twith a tab",
        },
        Line::Packed {
            file: a.clone(),
            pack: b.clone(),
            offset: 4096,
            path: b"src/small",
        },
        Line::Chunk {
            chunk: b.clone(),
            first: b"src",
        },
    ];
    for line in &lines {
        let text = line.text();
        assert_eq!(Line::parse(&text).as_ref(), Some(line));
        assert_eq!(
            line_path(&text),
            match line {
                Line::Dir { path }
                | Line::Link { path, .. }
                | Line::File { path, .. }
                | Line::Packed { path, .. } => *path,
                Line::Chunk { first, .. } => *first,
            }
        );
    }
    // The format, pinned: what stored manifests hold.
    assert_eq!(
        texts(&lines.iter().map(Line::text).collect::<Vec<_>>()),
        [
            "d\tsrc".into(),
            "l\t../lib\0src/lib".into(),
            format!("f\t{} 1\tsrc/big\twith a tab", hex(&sha(b"a"))),
            format!(
                "p\t{} 1\t{} 1 4096\tsrc/small",
                hex(&sha(b"a")),
                hex(&sha(b"b"))
            ),
            format!("c\t{} 1\tsrc", hex(&sha(b"b"))),
        ]
    );
    for bad in [&b"x\tsrc"[..], b"f\tnot a ref\tsrc", b"p\tbad", b"d"] {
        assert_eq!(Line::parse(bad), None, "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn a_tree_is_its_lines_in_path_order() {
    let big = vec![b'x'; PACKED + 1];
    let contents: BTreeMap<Vec<u8>, Vec<u8>> = [
        (b"b/two".to_vec(), b"2".to_vec()),
        (b"a/one".to_vec(), b"1".to_vec()),
        (b"a/big".to_vec(), big.clone()),
    ]
    .into();
    let entries = vec![
        (b"b".to_vec(), Entry::Dir),
        file("b/two", b"2"),
        (b"a".to_vec(), Entry::Dir),
        file("a/one", b"1"),
        file("a/big", &big),
        (b"a/link".to_vec(), Entry::Link(b"one".to_vec())),
    ];
    let mut store = Store::default();
    let lines = lines_of(&entries, &contents, &mut store);
    // One pack of both small files, in path order: a/one, then b/two.
    let pack = String::from_utf8(Ref::of(b"12", &sha).text()).unwrap();
    assert_eq!(
        texts(&lines),
        [
            "d\ta".into(),
            format!("f\t{} {}\ta/big", hex(&sha(&big)), big.len()),
            "l\tone\0a/link".into(),
            format!("p\t{} 1\t{pack} 0\ta/one", hex(&sha(b"1"))),
            "d\tb".into(),
            format!("p\t{} 1\t{pack} 1\tb/two", hex(&sha(b"2"))),
        ]
    );
    assert_eq!(
        store.0.len(),
        1,
        "only the pack: a large file is the caller's to store"
    );
}

/// The pack lines of `lines`, by path.
fn pack_lines(lines: &[Vec<u8>]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    lines
        .iter()
        .filter(|l| l.starts_with(b"p\t"))
        .map(|l| (line_path(l).to_vec(), l.clone()))
        .collect()
}

#[test]
fn a_changed_file_changes_only_its_own_pack() {
    let all = files(3000, 100);
    let entries: Vec<_> = all.iter().map(|(p, b)| file(p, b)).collect();
    let contents: BTreeMap<_, _> = all
        .iter()
        .map(|(p, b)| (p.clone().into_bytes(), b.clone()))
        .collect();
    let mut store = Store::default();
    let before = pack_lines(&lines_of(&entries, &contents, &mut store));
    let packs = store.0.len();
    assert!(packs > 3, "3000 files make several packs ({packs})");

    // One file in the middle changes.
    let (mut entries2, mut contents2) = (entries.clone(), contents.clone());
    let changed = b"dir/f01500".to_vec();
    entries2[1500] = file("dir/f01500", b"changed");
    contents2.insert(changed.clone(), b"changed".to_vec());
    let after = pack_lines(&lines_of(&entries2, &contents2, &mut store));
    assert_eq!(store.0.len(), packs + 1, "one new pack");
    let differ: Vec<_> = before.keys().filter(|p| before[*p] != after[*p]).collect();
    let pack_of = |lines: &BTreeMap<Vec<u8>, Vec<u8>>, p: &[u8]| {
        Line::parse(&lines[p]).and_then(|l| l.blob().cloned())
    };
    let new_pack = pack_of(&after, &changed);
    assert!(differ.iter().all(|p| pack_of(&after, p) == new_pack));
}

#[test]
fn a_pack_ends_at_its_most_bytes() {
    let all = files(200, PACKED);
    let entries: Vec<_> = all.iter().map(|(p, b)| file(p, b)).collect();
    let contents: BTreeMap<_, _> = all
        .iter()
        .map(|(p, b)| (p.clone().into_bytes(), b.clone()))
        .collect();
    let mut store = Store::default();
    lines_of(&entries, &contents, &mut store);
    assert!(store.0.values().all(|p| p.len() <= PACK_MAX));
    assert!(
        store.0.values().any(|p| p.len() == PACK_MAX),
        "64 files of 64 KiB"
    );
}

/// `n` directory lines, each path long enough to make a large manifest.
fn dir_lines(n: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| format!("d\tnode_modules/package-{i:06}/lib").into_bytes())
        .collect()
}

#[test]
fn a_small_manifest_is_one_blob() {
    let lines = dir_lines(10);
    let mut store = Store::default();
    let root = store_lines(lines.clone(), &sha, &mut |d| store.put(d));
    let mut joined: Vec<u8> = lines.join(&b'\n');
    joined.push(b'\n');
    assert_eq!(store.0.get(&root.hash), Some(&joined));
}

#[test]
fn a_large_manifest_is_chunks_that_read_back_as_its_lines() {
    let lines = dir_lines(20_000);
    let mut store = Store::default();
    let root = store_lines(lines.clone(), &sha, &mut |d| store.put(d));
    // Chunks, and their list: a line's cut is random, so sizes vary.
    assert!(store.0.len() > 2, "cut into chunks ({})", store.0.len());
    assert!(store.0.values().all(|c| c.len() <= CHUNK_MAX));

    let mut out = Vec::new();
    let data = Rc::new(store.0[&root.hash].clone());
    let got = manifest_lines(&|r| store.get(r), data.clone(), &mut out);
    assert_eq!(got, Poll::Ready(Some(())));
    let read: Vec<Vec<u8>> = out.iter().map(|(b, r)| b[r.clone()].to_vec()).collect();
    assert_eq!(read, lines);

    // A chunk asked for and not here yet: pending; one missing: none.
    let mut out = Vec::new();
    assert_eq!(
        manifest_lines(&|_| Poll::Pending, data.clone(), &mut out),
        Poll::Pending
    );
    let mut out = Vec::new();
    assert_eq!(
        manifest_lines(&|_| Poll::Ready(None), data, &mut out),
        Poll::Ready(None)
    );
}

#[test]
fn removing_a_package_changes_only_the_chunks_around_it() {
    let lines = dir_lines(20_000);
    let mut store = Store::default();
    store_lines(lines.clone(), &sha, &mut |d| store.put(d));
    let before = store.0.len();
    let mut fewer = lines.clone();
    fewer.drain(10_000..10_005);
    store_lines(fewer, &sha, &mut |d| store.put(d));
    // The chunk that held them, and the lists above it.
    let new = store.0.len() - before;
    assert!((1..=4).contains(&new), "{new} new blobs");
}

/// A manifest's lines as `manifest_lines` gives them, from `lines`.
fn at(lines: &[&str]) -> Vec<At> {
    let mut data = lines.join("\n").into_bytes();
    data.push(b'\n');
    let data = Rc::new(data);
    let mut out = Vec::new();
    let got = manifest_lines(&|_| Poll::Ready(None), data, &mut out);
    assert_eq!(got, Poll::Ready(Some(())));
    out
}

#[test]
fn a_part_is_the_lines_under_its_path() {
    let (a, b) = (hex(&sha(b"a")), hex(&sha(b"b")));
    let lines = [
        "d\tsrc".into(),
        "d\tsrc/lib".into(),
        format!("p\t{a} 1\t{b} 9 0\tsrc/lib/x"),
        "l\tx\0src/lib/y".into(),
        format!("f\t{a} 1\tsrc/main"),
        "d\tsrcs".into(),
        format!("f\t{b} 1\tsrcs/other"),
    ];
    let lines = at(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    let (part, blobs) = cut(&lines, b"src").expect("src is a directory");
    assert_eq!(
        texts(&part),
        [
            "d\tlib".into(),
            format!("p\t{a} 1\t{b} 9 0\tlib/x"),
            "l\tx\0lib/y".into(),
            format!("f\t{a} 1\tmain"),
        ]
    );
    let mut both = vec![a.into_bytes(), b.into_bytes()];
    both.sort();
    assert_eq!(blobs, both);
    assert_eq!(cut(&lines, b"").map(|(p, _)| p.len()), Some(7));
    assert_eq!(cut(&lines, b"src/main"), None, "a file isn't a directory");
    assert_eq!(cut(&lines, b"nothing"), None);
}

#[test]
fn a_link_target_may_hold_tabs() {
    let line = Line::Link {
        target: b"a\tb",
        path: b"dir/c\td",
    };
    let text = line.text();
    assert_eq!(text, b"l\ta\tb\0dir/c\td");
    assert_eq!(Line::parse(&text), Some(line));
    assert_eq!(line_path(&text), b"dir/c\td");
    // A link's line without its NUL is damaged.
    assert_eq!(Line::parse(b"l\ta\tb"), None);
}
