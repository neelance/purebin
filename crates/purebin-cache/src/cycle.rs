//! The cache's reads and writes on a remote cache, as gRPC calls
//! (`crate::remote`). A cycle does the writes queued, then reads what
//! lookups asked for, in rounds of calls the proxy makes side by side:
//! 1. which blobs to write the server lacks (`FindMissingBlobs`), and the
//!    lists lines are added to (`GetActionResult`);
//! 2. the writes: blobs it lacks (`BatchUpdateBlobs`, a large one with
//!    ByteStream), records (`UpdateActionResult`), lists with their new
//!    lines;
//! 3. the reads: records (`GetActionResult`, inlined), blobs
//!    (`BatchReadBlobs`, a large one with ByteStream, zstd-compressed);
//! 4. the blob of a record too large to be inlined.
//!
//! Lookups that ask for more meanwhile wait for the next cycle. Blobs read
//! are checked against their hash and size; anything that fails counts as
//! missing (a later miss, never a wrong result). A read that failed (the
//! remote cache not reached in the proxy's tries, a round not sent for
//! lack of RAM) is told apart from one not found only in the summary.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;

use purebin_machine::clock;
use purebin_machine::hash::{hex, sha256};

use super::{Cache, Lookup, Write};
use crate::msg;
use crate::remote::{self, Call, NOT_FOUND, Remote, Reply, UNAVAILABLE};

/// A blob larger than this goes with ByteStream, in chunks of this size.
/// Smaller ones go in batch calls of up to `BATCH` bytes, since the server
/// takes messages of up to 4 MiB.
const CHUNK: usize = 1 << 20;
const BATCH: usize = 3 << 20;
/// Blobs per `BatchReadBlobs` call. bazel-remote gets a batch's blobs one
/// after another, and with a bucket behind it each it lacks is a request
/// to the bucket (some 80 ms): a round's reads go in many small calls,
/// which it serves side by side.
const BATCH_READS: usize = 8;
/// Bytes of blobs per write round.
const ROUND: usize = 64 << 20;
/// Digests per `FindMissingBlobs` call.
const FIND: usize = 4096;
/// The largest action result written, since the server takes messages of
/// up to 4 MiB. A list over it drops its oldest lines (`write_round`); a
/// record is far smaller, its terminal output cut where it's made
/// (`store_result`).
const RESULT_MAX: usize = 3 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stage {
    Check,
    Write,
    Read,
    Follow,
    Done,
}

/// Something read for lookups: entry `path` in their `got`, the blob
/// `hash` of `size` bytes (a blob's own, or a large record's).
struct Target {
    lookups: Vec<Rc<Lookup>>,
    path: Vec<u8>,
    hash: Vec<u8>,
    size: u64,
}

impl Target {
    /// True if a program that opened its file waits for it.
    fn on_demand(&self) -> bool {
        self.lookups.iter().any(|l| l.on_demand.get())
    }
}

/// What a call of the round in flight is for.
enum Then {
    Missing,
    /// The list at a path, for lines added to it.
    List(Vec<u8>),
    /// Blobs written in a batch: their paths, for reports.
    WroteBlobs(Vec<Vec<u8>>),
    /// A record written (`UpdateActionResult`): its path, for reports.
    WroteRecord(Vec<u8>),
    /// A blob written with ByteStream: its path and size.
    Streamed(Vec<u8>, u64),
    Record(Vec<Rc<Lookup>>, Vec<u8>),
    /// A file fetched (`url/<url>`).
    Fetched(Vec<Rc<Lookup>>, Vec<u8>),
    Blobs(Vec<Target>),
    Stream(Target),
}

pub(super) struct Cycle {
    stage: Stage,
    writes: Vec<Write>,
    /// Blob hashes the server lacks; `None` if it couldn't say (all are
    /// written).
    missing: Option<BTreeSet<Vec<u8>>>,
    /// The lists lines are added to, as read; `None` if one couldn't be.
    lists: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    /// Lookups whose entries this cycle reads.
    lookups: Vec<Rc<Lookup>>,
    /// Large records' blobs, read last.
    follow: Vec<Target>,
    then: Vec<Then>,
    /// When it began (`uptime_ns`).
    began: u64,
    /// The round in flight: its stage, when it was sent, its calls.
    round: Option<(Stage, u64, usize)>,
}

/// A remote cache's counters, for the summary and, while `TIMELINE`, a
/// line per round.
#[derive(Default)]
pub(super) struct Stats {
    cycles: u64,
    /// Time with a cycle under way.
    cycling_ns: u64,
    /// Per stage (check, write, read, follow, by `Stage`).
    rounds: [Rounds; 4],
    /// Time spent preparing rounds (encoding, the batch file) and taking
    /// answers (decoding, hashing blobs).
    preparing_ns: u64,
    answering_ns: u64,
    /// Lookups done, their time from being queued to being done, the
    /// longest.
    lookups: u64,
    waited_ns: u64,
    longest_ns: u64,
    /// Action results (records and lists).
    results_read: Reads,
    results_written: Writes,
    /// Contents (blobs).
    blobs_read: Reads,
    /// Of those, files' bytes read when a program opened one: none when
    /// every run hits and no program reads an output larger than what's
    /// read with its manifest.
    files_read: Reads,
    /// Blobs checked before writing, and how many of them the server
    /// lacked.
    blobs_checked: u64,
    blobs_lacked: u64,
    blobs_written: Writes,
    /// Reads that failed, counted as not found above too.
    reads_failed: u64,
}

/// A stage's rounds: how many, their calls, the time from sending to the
/// last answer.
#[derive(Default, Clone, Copy)]
struct Rounds {
    rounds: u64,
    calls: u64,
    ns: u64,
}

/// Entries read: found, not found, and the bytes of those found.
#[derive(Default, Clone, Copy)]
struct Reads {
    found: u64,
    absent: u64,
    bytes: u64,
}

impl Reads {
    /// One read: its bytes, or `None` if not found.
    fn count(&mut self, found: Option<usize>) {
        match found {
            Some(n) => (self.found, self.bytes) = (self.found + 1, self.bytes + n as u64),
            None => self.absent += 1,
        }
    }
}

/// Entries written, and their bytes.
#[derive(Default, Clone, Copy)]
struct Writes {
    count: u64,
    bytes: u64,
}

/// A klog line per round, with times. The proxy prints its side.
const TIMELINE: bool = false;

fn ms(ns: u64) -> u64 {
    ns / 1_000_000
}

/// `n` bytes for people: B, KB, MB or GB (powers of 1024), one decimal
/// below 10. In integers: the kernel has no floating point.
fn size(n: u64) -> String {
    let units = ["B", "KB", "MB", "GB"];
    let (mut tenths, mut u) = (n * 10, 0);
    while tenths >= 10_000 && u < units.len() - 1 {
        tenths = tenths * 10 / 1024 / 10;
        u += 1;
    }
    match (u, tenths) {
        (0, _) => format!("{n} B"),
        (_, 0..100) => format!("{}.{} {}", tenths / 10, tenths % 10, units[u]),
        _ => format!("{} {}", (tenths + 5) / 10, units[u]),
    }
}

/// `ns` for people: ms below 10 s, else s.
fn time(ns: u64) -> String {
    match ns {
        0..10_000_000_000 => format!("{} ms", ms(ns)),
        _ => format!("{} s", ns / 1_000_000_000),
    }
}

impl Stats {
    pub(super) fn report(&self, r: &Remote) {
        let line = |l: String| purebin_machine::klog!("{l}");
        let connected = match r.connected.get() {
            0 => "never connected".into(),
            at => format!("connected at {} ms", ms(at)),
        };
        line(format!(
            "remote cache: {} sent, {} received in {} batches, {} under way (proxy {connected})",
            size(r.sent.get()),
            size(r.received.get()),
            r.batches.get(),
            time(self.cycling_ns),
        ));
        let Reads {
            found,
            absent,
            bytes,
        } = self.results_read;
        let Writes {
            count: written,
            bytes: written_bytes,
        } = self.results_written;
        line(format!(
            "  action results: {} read, {found} found ({}), {absent} not found; {written} written ({})",
            found + absent,
            size(bytes),
            size(written_bytes),
        ));
        let (b, f) = (self.blobs_read, self.files_read);
        let (found, absent, bytes) = (b.found - f.found, b.absent - f.absent, b.bytes - f.bytes);
        let (checked, lacked) = (self.blobs_checked, self.blobs_lacked);
        let Writes {
            count: written,
            bytes: written_bytes,
        } = self.blobs_written;
        line(format!(
            "  contents: {} read, {found} found ({}), {absent} not found; {checked} to write, {lacked} not there yet, {written} written ({})",
            found + absent,
            size(bytes),
            size(written_bytes),
        ));
        line(format!(
            "  file contents on demand: {} read, {} found ({}), {} not found",
            f.found + f.absent,
            f.found,
            size(f.bytes),
            f.absent,
        ));
        let waited = self.waited_ns.checked_div(self.lookups).unwrap_or(0);
        let failed = match self.reads_failed {
            0 => String::new(),
            n => format!("; {n} reads failed (counted as not found)"),
        };
        line(format!(
            "  lookups: {} answered, after {} on average, the longest {}{failed}",
            self.lookups,
            time(waited),
            time(self.longest_ns),
        ));
        let names = ["check", "write", "read", "follow"];
        let mut rounds = String::new();
        for (name, r) in names.iter().zip(self.rounds) {
            if r.rounds > 0 {
                rounds += &format!("{name} {} ({} calls, {}), ", r.rounds, r.calls, time(r.ns));
            }
        }
        line(format!(
            "  {} cycles, rounds: {rounds}kernel: {} preparing, {} taking answers",
            self.cycles,
            time(self.preparing_ns),
            time(self.answering_ns),
        ));
    }
}

impl Cycle {
    /// True until its writes are done, by its stage or the round in
    /// flight's: the stage moves on once the last write round is sent.
    pub(super) fn writing(&self) -> bool {
        matches!(self.stage, Stage::Check | Stage::Write)
            || matches!(self.round, Some((Stage::Check | Stage::Write, ..)))
    }
}

impl Cache {
    /// Takes the answers that came through the proxy. Once the round in
    /// flight is answered, sends the next, or a new cycle's when one ends
    /// and there's more to do.
    pub(super) fn serve_remote(&self, remote: &Remote) -> bool {
        let now = clock::uptime_ns;
        let t = now();
        let mut moved = remote.pump(&mut |i, reply| self.answered(i, reply));
        if moved {
            self.stats.borrow_mut().answering_ns += now() - t;
        }
        if remote.busy() {
            return moved;
        }
        if let Some(c) = self.cycle.borrow_mut().as_mut()
            && let Some((stage, sent, calls)) = c.round.take()
        {
            c.then.clear(); // the round's calls are all answered
            let t = now();
            let mut st = self.stats.borrow_mut();
            let r = &mut st.rounds[stage as usize];
            r.rounds += 1;
            r.calls += calls as u64;
            r.ns += t - sent;
            if TIMELINE {
                purebin_machine::klog!(
                    "cache: {stage:?} round at {} ms: {calls} calls answered in {} ms",
                    ms(sent),
                    ms(t - sent)
                );
            }
        }
        loop {
            let t = now();
            if self.cycle.borrow().is_none() {
                let writes = mem::take(&mut *self.writes.borrow_mut());
                if writes.is_empty() && self.lookups.borrow().is_empty() {
                    return moved;
                }
                *self.cycle.borrow_mut() = Some(Cycle {
                    stage: Stage::Check,
                    writes,
                    missing: Some(BTreeSet::new()),
                    lists: BTreeMap::new(),
                    lookups: Vec::new(),
                    follow: Vec::new(),
                    then: Vec::new(),
                    began: t,
                    round: None,
                });
            }
            if let Some((stage, calls)) = self.next_round() {
                if !remote.send(&calls) {
                    purebin_machine::klog!(
                        "cache: no RAM for a batch of {} calls: they fail",
                        calls.len()
                    );
                    // Answered as failed, as the proxy would: what each
                    // call was for is done with, as after any round.
                    for i in 0..calls.len() {
                        self.answered(i, Reply::unavailable());
                    }
                    self.cycle.borrow_mut().as_mut().unwrap().then.clear();
                    continue;
                }
                let sent = now();
                self.cycle.borrow_mut().as_mut().unwrap().round = Some((stage, sent, calls.len()));
                self.stats.borrow_mut().preparing_ns += sent - t;
                return true;
            }
            // The cycle is done: its lookups compute again, unless they
            // asked for more meanwhile.
            let c = self.cycle.borrow_mut().take().unwrap();
            let t = now();
            let mut st = self.stats.borrow_mut();
            st.cycles += 1;
            st.cycling_ns += t - c.began;
            drop(st);
            for l in c.lookups {
                if l.want.borrow().is_empty() {
                    l.queued.set(false);
                    if let Some(w) = l.waker.take() {
                        w.wake();
                    }
                    let waited = t - l.since.get();
                    let mut st = self.stats.borrow_mut();
                    st.lookups += 1;
                    st.waited_ns += waited;
                    st.longest_ns = st.longest_ns.max(waited);
                } else if !self.lookups.borrow().iter().any(|q| Rc::ptr_eq(q, &l)) {
                    self.lookups.borrow_mut().push(l);
                }
            }
            moved = true;
        }
    }

    /// The next round's stage and calls, moving through the stages;
    /// `None` once the cycle is done.
    fn next_round(&self) -> Option<(Stage, Vec<Call>)> {
        let mut cycle = self.cycle.borrow_mut();
        let c = cycle.as_mut().unwrap();
        loop {
            let mut calls = Vec::new();
            match c.stage {
                Stage::Check => self.check(c, &mut calls),
                Stage::Write => self.write_round(c, &mut calls),
                Stage::Read => {
                    // Each entry once, for all the lookups that want it.
                    let mut wanted: Vec<(Vec<u8>, u64, Vec<Rc<Lookup>>)> = Vec::new();
                    let mut at: BTreeMap<Vec<u8>, usize> = BTreeMap::new();
                    for l in mem::take(&mut *self.lookups.borrow_mut()) {
                        for (path, size) in mem::take(&mut *l.want.borrow_mut()) {
                            l.want_sizes.borrow_mut().insert(path.clone(), size);
                            match at.get(&path) {
                                Some(&i) => wanted[i].2.push(l.clone()),
                                None => {
                                    at.insert(path.clone(), wanted.len());
                                    wanted.push((path, size, alloc::vec![l.clone()]));
                                }
                            }
                        }
                        c.lookups.push(l);
                    }
                    let mut targets = Vec::new();
                    for (path, size, lookups) in wanted {
                        if let Some(url) = path.strip_prefix(b"url/") {
                            let mut body = Vec::new();
                            remote::frame_bytes(&mut body, url);
                            calls.push(Call {
                                path: remote::FETCH,
                                body,
                                unzstd: 0,
                            });
                            c.then.push(Then::Fetched(lookups, path));
                            continue;
                        }
                        match path.strip_prefix(b"ac/") {
                            Some(key) => {
                                let req = msg::GetActionResultRequest {
                                    action_digest: Some(remote::record_digest(key)),
                                    inline_stdout: true,
                                };
                                calls.push(call(remote::GET_RESULT, &req));
                                c.then.push(Then::Record(lookups, path));
                            }
                            None => {
                                let hash = path.strip_prefix(b"cas/").unwrap_or(&path).to_vec();
                                targets.push(Target {
                                    lookups,
                                    path,
                                    hash,
                                    size,
                                });
                            }
                        }
                    }
                    read_blobs(targets, &mut calls, &mut c.then);
                }
                Stage::Follow => read_blobs(mem::take(&mut c.follow), &mut calls, &mut c.then),
                Stage::Done => return None,
            }
            let stage = c.stage;
            c.stage = match c.stage {
                Stage::Check => Stage::Write,
                // A round's worth written: the rest in the next.
                Stage::Write if !c.writes.is_empty() => Stage::Write,
                Stage::Write => Stage::Read,
                Stage::Read => Stage::Follow,
                _ => Stage::Done,
            };
            if !calls.is_empty() {
                return Some((stage, calls));
            }
        }
    }

    /// Round 1: which blobs the server lacks; the lists to add lines to.
    fn check(&self, c: &mut Cycle, calls: &mut Vec<Call>) {
        let mut digests = Vec::new();
        for w in &c.writes {
            match w {
                Write::Put(path, data) => {
                    if let Some(hash) = path.strip_prefix(b"cas/") {
                        digests.push(remote::digest(hash, data.as_slice().len() as u64));
                    }
                }
                Write::Add(path, _) => {
                    if !c.lists.contains_key(path) {
                        c.lists.insert(path.clone(), None);
                        let key = path.strip_prefix(b"ac/").unwrap_or(path);
                        let req = msg::GetActionResultRequest {
                            action_digest: Some(remote::record_digest(key)),
                            inline_stdout: true,
                        };
                        calls.push(call(remote::GET_RESULT, &req));
                        c.then.push(Then::List(path.clone()));
                    }
                }
            }
        }
        self.stats.borrow_mut().blobs_checked += digests.len() as u64;
        for chunk in digests.chunks(FIND) {
            calls.push(call(
                remote::FIND_MISSING,
                &msg::FindMissingBlobsRequest {
                    blob_digests: chunk.to_vec(),
                },
            ));
            c.then.push(Then::Missing);
        }
    }

    /// Round 2: the writes (the last of a record's, each blob once), in
    /// rounds of up to `ROUND` bytes of blobs, since their requests are
    /// built in the kernel's heap. Records and lists go in the last round,
    /// in the same batch as its blobs, whose calls the proxy runs at once:
    /// another kernel may see a record a moment before a blob it names,
    /// which reads as lost (a miss).
    fn write_round(&self, c: &mut Cycle, calls: &mut Vec<Call>) {
        let mut writes = mem::take(&mut c.writes);
        // The blobs it lacks first, each once, up to a round's worth.
        let mut seen = BTreeSet::new();
        let (mut round, mut rest, mut bytes) = (Vec::new(), Vec::new(), 0);
        for w in writes.drain(..) {
            let blob = match &w {
                Write::Put(path, data) => path
                    .strip_prefix(b"cas/")
                    .map(|h| (h.to_vec(), data.as_slice().len())),
                Write::Add(..) => None,
            };
            match blob {
                Some((hash, len)) => {
                    let wanted = c.missing.as_ref().is_none_or(|m| m.contains(&hash));
                    if !wanted || !seen.insert(hash) {
                        continue;
                    }
                    if bytes > 0 && bytes + len > ROUND {
                        rest.push(w);
                    } else {
                        bytes += len;
                        round.push(w);
                    }
                }
                None => rest.push(w),
            }
        }
        let more = rest
            .iter()
            .any(|w| matches!(w, Write::Put(path, _) if path.starts_with(b"cas/")));
        let writes = if more {
            c.writes = rest;
            round
        } else {
            round.extend(rest);
            round
        };
        let mut blobs: Vec<(&[u8], &[u8])> = Vec::new();
        let mut records: BTreeMap<&[u8], &[u8]> = BTreeMap::new();
        let mut lines: BTreeMap<&[u8], Vec<&[u8]>> = BTreeMap::new();
        for w in &writes {
            match w {
                Write::Put(path, data) => match path.strip_prefix(b"cas/") {
                    Some(hash) => blobs.push((hash, data.as_slice())),
                    None => {
                        records.insert(path, data.as_slice());
                    }
                },
                Write::Add(path, line) => lines.entry(path).or_default().push(line),
            }
        }
        // Blobs: large ones streamed, the rest in batches.
        let mut group: Vec<(&[u8], &[u8])> = Vec::new();
        let mut group_bytes = 0;
        let flush =
            |group: &mut Vec<(&[u8], &[u8])>, calls: &mut Vec<Call>, then: &mut Vec<Then>| {
                if group.is_empty() {
                    return;
                }
                let mut body = Vec::new();
                remote::update_blobs(&mut body, group);
                calls.push(Call {
                    path: remote::UPDATE_BLOBS,
                    body,
                    unzstd: 0,
                });
                then.push(Then::WroteBlobs(
                    group
                        .iter()
                        .map(|(h, _)| [&b"cas/"[..], h].concat())
                        .collect(),
                ));
                group.clear();
            };
        {
            let mut st = self.stats.borrow_mut();
            st.blobs_written.count += blobs.len() as u64;
            st.blobs_written.bytes += blobs.iter().map(|(_, d)| d.len() as u64).sum::<u64>();
        }
        for (hash, data) in blobs {
            if data.len() > CHUNK {
                let mut body = Vec::new();
                self.temp.set(self.temp.get() + 1);
                let resource = format!(
                    "uploads/{}/blobs/{}/{}",
                    upload_id(hash, self.temp.get()),
                    String::from_utf8_lossy(hash),
                    data.len()
                );
                for (i, chunk) in data.chunks(CHUNK).enumerate() {
                    let offset = i * CHUNK;
                    let head = msg::WriteHead {
                        resource_name: if i == 0 {
                            resource.clone()
                        } else {
                            String::new()
                        },
                        write_offset: offset as i64,
                        finish_write: offset + chunk.len() == data.len(),
                    };
                    remote::write_request(&mut body, &head, chunk);
                }
                calls.push(Call {
                    path: remote::WRITE,
                    body,
                    unzstd: 0,
                });
                c.then.push(Then::Streamed(
                    [&b"cas/"[..], hash].concat(),
                    data.len() as u64,
                ));
                continue;
            }
            if group_bytes + data.len() > BATCH {
                flush(&mut group, calls, &mut c.then);
                group_bytes = 0;
            }
            group_bytes += data.len();
            group.push((hash, data));
        }
        flush(&mut group, calls, &mut c.then);
        // Records, and lists with their new lines.
        let mut put = |path: &[u8], data: Vec<u8>, calls: &mut Vec<Call>| {
            let mut st = self.stats.borrow_mut();
            st.results_written.count += 1;
            st.results_written.bytes += data.len() as u64;
            drop(st);
            debug_assert!(
                data.len() <= RESULT_MAX,
                "cache: an action result over RESULT_MAX"
            );
            let key = path.strip_prefix(b"ac/").unwrap_or(path);
            let req = msg::UpdateActionResultRequest {
                action_digest: Some(remote::record_digest(key)),
                action_result: Some(msg::ActionResult {
                    stdout_raw: data,
                    stdout_digest: None,
                }),
            };
            calls.push(call(remote::UPDATE_RESULT, &req));
            c.then.push(Then::WroteRecord(path.to_vec()));
        };
        for (path, data) in records {
            put(path, data.to_vec(), calls);
        }
        for (path, new) in lines {
            let Some(Some(mut list)) = c.lists.get(path).cloned() else {
                purebin_machine::klog!(
                    "cache: {} couldn't be read: not added to",
                    String::from_utf8_lossy(path)
                );
                continue;
            };
            let before = list.len();
            for line in new {
                if !list.split(|&b| b == b'\n').any(|l| l == line) {
                    list.extend_from_slice(line);
                    list.push(b'\n');
                }
            }
            if list.len() > RESULT_MAX {
                // Its oldest lines go, to the end of a line: their runs'
                // results are no longer found, the newest are.
                let over = list.len() - RESULT_MAX;
                let cut = over
                    + list[over - 1..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .unwrap_or(0);
                let dropped = list[..cut].iter().filter(|&&b| b == b'\n').count();
                list.drain(..cut);
                purebin_machine::klog!(
                    "cache: {} is over {} bytes: its oldest {dropped} shapes dropped",
                    String::from_utf8_lossy(path),
                    RESULT_MAX
                );
            }
            if list.len() != before {
                put(path, list, calls);
            }
        }
    }

    /// An action result read: its bytes, or `None` if not found.
    fn count_result(&self, found: Option<usize>) {
        self.stats.borrow_mut().results_read.count(found);
    }

    /// A blob read: its bytes, or `None` if not found. `on_demand` if a
    /// program opened its file ([`Lookup::on_demand`]).
    fn count_blob(&self, found: Option<usize>, on_demand: bool) {
        let mut stats = self.stats.borrow_mut();
        stats.blobs_read.count(found);
        if on_demand {
            stats.files_read.count(found);
        }
    }

    /// Call `i` of the round in flight was answered.
    fn answered(&self, i: usize, reply: Reply) {
        let mut cycle = self.cycle.borrow_mut();
        let c = cycle.as_mut().expect("cache: an answer without a cycle");
        let then = mem::replace(&mut c.then[i], Then::Missing);
        match then {
            Then::Missing => match reply.decode::<msg::FindMissingBlobsResponse>() {
                Some(r) => {
                    self.stats.borrow_mut().blobs_lacked += r.missing_blob_digests.len() as u64;
                    if let Some(m) = c.missing.as_mut() {
                        m.extend(
                            r.missing_blob_digests
                                .into_iter()
                                .map(|d| d.hash.into_bytes()),
                        );
                    }
                }
                None => c.missing = None,
            },
            Then::List(path) => {
                let list = match (reply.status, reply.decode::<msg::ActionResult>()) {
                    (NOT_FOUND, _) => Some(Vec::new()),
                    (_, Some(r))
                        if r.stdout_raw.is_empty()
                            && r.stdout_digest.as_ref().is_some_and(|d| d.size_bytes > 0) =>
                    {
                        None
                    } // too large to inline: lists aren't
                    (_, Some(r)) => Some(r.stdout_raw),
                    _ => None,
                };
                self.count_result(
                    list.as_ref()
                        .filter(|_| reply.status != NOT_FOUND)
                        .map(Vec::len),
                );
                c.lists.insert(path, list);
            }
            Then::WroteBlobs(paths) => {
                // The call's status, and each blob's.
                let ok = reply.status == 0
                    && reply
                        .decode::<msg::BatchUpdateBlobsResponse>()
                        .is_none_or(|r| {
                            r.responses
                                .iter()
                                .all(|r| r.status.as_ref().is_none_or(|s| s.code == 0))
                        });
                if !ok {
                    purebin_machine::klog!(
                        "cache: writing {} failed (gRPC status {})",
                        String::from_utf8_lossy(&paths[0]),
                        reply.status
                    );
                }
            }
            Then::WroteRecord(path) => {
                // The reply is the record as stored; only the status counts.
                if reply.status != 0 {
                    purebin_machine::klog!(
                        "cache: writing {} failed (gRPC status {})",
                        String::from_utf8_lossy(&path),
                        reply.status
                    );
                }
            }
            Then::Streamed(path, size) => {
                if reply
                    .decode::<msg::WriteResponse>()
                    .is_none_or(|r| r.committed_size as u64 != size)
                {
                    purebin_machine::klog!(
                        "cache: writing {} failed (gRPC status {})",
                        String::from_utf8_lossy(&path),
                        reply.status
                    );
                }
            }
            Then::Record(l, path) => match (reply.status, reply.decode::<msg::ActionResult>()) {
                (_, Some(r)) => match r.stdout_digest {
                    Some(d) if r.stdout_raw.is_empty() && d.size_bytes > 0 => {
                        let size = d.size_bytes as u64;
                        self.count_result(Some(0)); // its bytes come as contents
                        c.follow.push(Target {
                            lookups: l,
                            path,
                            hash: d.hash.into_bytes(),
                            size,
                        });
                    }
                    _ => {
                        self.count_result(Some(r.stdout_raw.len()));
                        got(&l, path, Some(r.stdout_raw))
                    }
                },
                (status, None) => {
                    self.count_result(None);
                    if status != NOT_FOUND {
                        self.stats.borrow_mut().reads_failed += 1;
                        purebin_machine::klog!(
                            "cache: reading {} failed (gRPC status {status})",
                            String::from_utf8_lossy(&path)
                        );
                    }
                    got(&l, path, None)
                }
            },
            Then::Fetched(l, path) => {
                let url = String::from_utf8_lossy(&path[4..]).into_owned();
                let file = match reply.status {
                    0 => reply.messages().next().map(<[u8]>::to_vec),
                    NOT_FOUND => None,
                    status => {
                        purebin_machine::klog!(
                            "cache: fetching {url} failed (gRPC status {status})"
                        );
                        None
                    }
                };
                match &file {
                    Some(f) => purebin_machine::klog!("cache: fetched {url} ({} bytes)", f.len()),
                    None if reply.status == NOT_FOUND => {
                        purebin_machine::klog!("cache: fetching {url}: not there")
                    }
                    None => {}
                }
                got(&l, path, file)
            }
            Then::Blobs(targets) => {
                let r = reply.decode::<msg::BatchReadBlobsResponse>();
                if r.is_none() {
                    purebin_machine::klog!(
                        "cache: reading {} blobs failed (gRPC status {})",
                        targets.len(),
                        reply.status
                    );
                }
                let mut responses = r.map(|r| r.responses).unwrap_or_default();
                // Two targets may be the same blob (a large record's and an
                // entry's): each but the last gets a copy, the last takes
                // the bytes.
                let last: Vec<bool> = (0..targets.len())
                    .map(|i| !targets[i + 1..].iter().any(|u| u.hash == targets[i].hash))
                    .collect();
                for (t, last) in targets.into_iter().zip(last) {
                    let r = responses.iter_mut().find(|r| {
                        r.digest
                            .as_ref()
                            .is_some_and(|d| d.hash.as_bytes() == t.hash)
                    });
                    // Its own status: 0 found, else not found or failed.
                    let status = match &r {
                        Some(r) => r.status.as_ref().map_or(0, |s| s.code as u32),
                        None => UNAVAILABLE,
                    };
                    if status != 0 && status != NOT_FOUND {
                        self.stats.borrow_mut().reads_failed += 1;
                    }
                    let data = r.filter(|_| status == 0).map(|r| match last {
                        true => mem::take(&mut r.data),
                        false => r.data.clone(),
                    });
                    self.count_blob(data.as_ref().map(Vec::len), t.on_demand());
                    done(t, data);
                }
            }
            Then::Stream(t) => {
                let data = match reply.status {
                    0 => {
                        let mut data = Vec::with_capacity(t.size as usize);
                        for m in reply.messages() {
                            match <msg::ReadResponse as prost::Message>::decode(m) {
                                Ok(r) => data.extend_from_slice(&r.data),
                                Err(_) => break,
                            }
                        }
                        Some(data)
                    }
                    NOT_FOUND => None,
                    status => {
                        self.stats.borrow_mut().reads_failed += 1;
                        purebin_machine::klog!(
                            "cache: reading {} failed (gRPC status {status})",
                            String::from_utf8_lossy(&t.path)
                        );
                        None
                    }
                };
                self.count_blob(data.as_ref().map(Vec::len), t.on_demand());
                done(t, data);
            }
        }
    }
}

/// Calls reading `targets`: large ones streamed, the rest in batches.
fn read_blobs(targets: Vec<Target>, calls: &mut Vec<Call>, then: &mut Vec<Then>) {
    let mut group: Vec<Target> = Vec::new();
    let mut group_bytes = 0;
    let flush = |group: &mut Vec<Target>, calls: &mut Vec<Call>, then: &mut Vec<Then>| {
        if group.is_empty() {
            return;
        }
        let req = msg::BatchReadBlobsRequest {
            digests: group
                .iter()
                .map(|t| remote::digest(&t.hash, t.size))
                .collect(),
        };
        calls.push(call(remote::READ_BLOBS, &req));
        then.push(Then::Blobs(mem::take(group)));
    };
    for t in targets {
        if t.size as usize > CHUNK {
            // Compressed as the server keeps it (a third the size, for
            // the files tools are made of); the proxy decompresses it.
            let req = msg::ReadRequest {
                resource_name: format!(
                    "compressed-blobs/zstd/{}/{}",
                    String::from_utf8_lossy(&t.hash),
                    t.size
                ),
            };
            calls.push(Call {
                unzstd: t.size,
                ..call(remote::READ, &req)
            });
            then.push(Then::Stream(t));
            continue;
        }
        if group_bytes + t.size as usize > BATCH || group.len() == BATCH_READS {
            flush(&mut group, calls, then);
            group_bytes = 0;
        }
        group_bytes += t.size as usize;
        group.push(t);
    }
    flush(&mut group, calls, then);
}

/// A call with one request message.
fn call(path: &'static str, req: &impl prost::Message) -> Call {
    let mut body = Vec::new();
    remote::frame(&mut body, req);
    Call {
        path,
        body,
        unzstd: 0,
    }
}

/// `t`'s blob read (or not): kept for its lookup if it has the hash and
/// size asked for.
fn done(t: Target, data: Option<Vec<u8>>) {
    let data = data.filter(|d| {
        let ok = d.len() as u64 == t.size && hex(&sha256(d)).as_bytes() == t.hash;
        if !ok {
            purebin_machine::klog!(
                "cache: {} is damaged, ignored",
                String::from_utf8_lossy(&t.path)
            );
        }
        ok
    });
    got(&t.lookups, t.path, data);
}

/// Entry `path` of lookups `ls` read; `None` if it's not there.
fn got(ls: &[Rc<Lookup>], path: Vec<u8>, data: Option<Vec<u8>>) {
    let data = data.map(Rc::new);
    for l in ls {
        l.want_sizes.borrow_mut().remove(&path);
        l.got.borrow_mut().insert(path.clone(), data.clone());
    }
}

/// A ByteStream upload's UUID (one per upload), from the blob's hash and a
/// counter.
fn upload_id(hash: &[u8], n: u64) -> String {
    let h = String::from_utf8_lossy(hash);
    format!(
        "{}-{}-{}-{}-{:012x}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        n
    )
}
