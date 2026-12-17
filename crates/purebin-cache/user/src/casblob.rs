//! bazel-remote's content-addressed blobs as it stores them, on its disk
//! and in a bucket behind it (`cas.v2/<sha256>`): a zstd skippable frame
//! holding a header, then the blob in chunks of [`CHUNK`] bytes, each
//! compressed on its own so that a read from an offset starts at its
//! chunk. All numbers little-endian:
//! - `u32` the skippable frame's magic number ([`MAGIC`]), `u32` the size
//!   of the rest of the header;
//! - `i64` the blob's size, `u8` compression (1, zstd: what bazel-remote
//!   writes), `u32` the chunk size;
//! - `i64` the number of offsets, then each `i64` offset: where each chunk
//!   starts in the file, and last the file's size.
//!
//! bazel-remote's `cache/disk/casblob` is the other side.
//! Shared by the proxy that serves a bucket (`cache-gcs`) and xtask,
//! which puts store paths there before boot.

use ruzstd::decoding::FrameDecoder;
use ruzstd::encoding::{CompressionLevel, compress_to_vec};

/// A zstd skippable frame's magic number, the one bazel-remote uses.
const MAGIC: u32 = 0x184D2A50;
/// The chunk size bazel-remote writes, 1 MiB.
const CHUNK: usize = 1 << 20;
/// Where the offsets start: magic, frame size, blob size, compression,
/// chunk size, number of offsets.
const OFFSETS: usize = 4 + 4 + 8 + 1 + 4 + 8;

/// `data` as a `cas.v2` blob: zstd, in chunks. `data` isn't empty
/// (bazel-remote never stores an empty blob: its digest is always there).
pub(crate) fn encode(data: &[u8]) -> Vec<u8> {
    assert!(!data.is_empty(), "casblob: an empty blob");
    let chunks: Vec<Vec<u8>> = data
        .chunks(CHUNK)
        .map(|c| compress_to_vec(c, CompressionLevel::Fastest))
        .collect();
    let offsets = chunks.len() + 1;
    let header = OFFSETS + 8 * offsets;
    let size = header + chunks.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.extend_from_slice(&((header - 8) as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as i64).to_le_bytes());
    out.push(1);
    out.extend_from_slice(&(CHUNK as u32).to_le_bytes());
    out.extend_from_slice(&(offsets as i64).to_le_bytes());
    let mut at = header;
    for c in &chunks {
        out.extend_from_slice(&(at as i64).to_le_bytes());
        at += c.len();
    }
    out.extend_from_slice(&(at as i64).to_le_bytes());
    for c in &chunks {
        out.extend_from_slice(c);
    }
    debug_assert_eq!(out.len(), size);
    out
}

/// The blob in `file`, a `cas.v2` blob, checked as bazel-remote checks
/// it: its header, and its size once decompressed.
#[allow(dead_code)] // xtask only encodes
pub(crate) fn decode(file: &[u8]) -> Result<Vec<u8>, String> {
    let u32_at = |at: usize| {
        file.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let i64_at = |at: usize| {
        file.get(at..at + 8)
            .map(|b| i64::from_le_bytes(b.try_into().unwrap()))
    };
    let short = || format!("a blob of {} bytes, shorter than its header", file.len());
    if u32_at(0).ok_or_else(short)? != MAGIC {
        return Err("not a cas.v2 blob: no header".into());
    }
    let frame = u32_at(4).ok_or_else(short)? as usize;
    let size = i64_at(8).ok_or_else(short)?;
    let compression = *file.get(16).ok_or_else(short)?;
    let offsets = i64_at(21).ok_or_else(short)?;
    if size <= 0 || !(2..=1 << 40).contains(&offsets) {
        return Err(format!("a header of size {size} and {offsets} offsets"));
    }
    let offsets = offsets as usize;
    if frame != OFFSETS - 8 + 8 * offsets {
        return Err(format!(
            "a header frame of {frame} bytes for {offsets} offsets"
        ));
    }
    let table: Vec<usize> = (0..offsets)
        .map(|i| i64_at(OFFSETS + 8 * i).map(|o| o as usize))
        .collect::<Option<_>>()
        .ok_or_else(short)?;
    if table[0] != OFFSETS + 8 * offsets
        || table.windows(2).any(|w| w[0] >= w[1])
        || table[offsets - 1] != file.len()
    {
        return Err(format!(
            "offsets {table:?} in a file of {} bytes",
            file.len()
        ));
    }
    let size = size as usize;
    if compression != 1 {
        return Err(format!("compression {compression}"));
    }
    let mut data = Vec::with_capacity(size);
    for w in table.windows(2) {
        FrameDecoder::new()
            .decode_all_to_vec(&file[w[0]..w[1]], &mut data)
            .map_err(|e| format!("zstd: {e}"))?;
    }
    if data.len() != size {
        return Err(format!(
            "{} bytes once decompressed, not {size}",
            data.len()
        ));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blob as bazel-remote 2.6 wrote it: `purebin casblob fixture\n`.
    const WRITTEN: [u8; 82] = [
        0x50, 0x2a, 0x4d, 0x18, 0x25, 0x00, 0x00, 0x00, 0x18, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x52, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x00, 0xc1, 0x00, 0x00, 0x70, 0x75, 0x72, 0x65, 0x62, 0x69,
        0x6e, 0x20, 0x63, 0x61, 0x73, 0x62, 0x6c, 0x6f, 0x62, 0x20, 0x66, 0x69, 0x78, 0x74, 0x75,
        0x72, 0x65, 0x0a, 0x5a, 0x24, 0x69, 0x7d,
    ];

    #[test]
    fn reads_bazel_remotes() {
        assert_eq!(decode(&WRITTEN).unwrap(), b"purebin casblob fixture\n");
    }

    #[test]
    fn writes_its_header() {
        let blob = encode(b"purebin casblob fixture\n");
        // Everything but the compressed chunk's size, and so the end.
        assert_eq!(blob[..37], WRITTEN[..37]);
        assert_eq!(blob[37..45], (blob.len() as i64).to_le_bytes());
    }

    #[test]
    fn round_trips_in_chunks() {
        for size in [1, CHUNK - 1, CHUNK, 2 * CHUNK + 5] {
            let data: Vec<u8> = (0..size).map(|i| (i * 7 % 251) as u8).collect();
            let blob = encode(&data);
            let offsets = i64::from_le_bytes(blob[21..29].try_into().unwrap());
            assert_eq!(offsets as usize, data.len().div_ceil(CHUNK) + 1);
            assert_eq!(decode(&blob).unwrap(), data);
        }
    }

    #[test]
    fn refuses_damage() {
        let mut short = WRITTEN.to_vec();
        short.pop();
        assert!(decode(&short).is_err());
        let mut wrong_size = WRITTEN.to_vec();
        wrong_size[8] += 1;
        assert!(decode(&wrong_size).is_err());
        assert!(decode(b"not a blob").is_err());
    }
}
