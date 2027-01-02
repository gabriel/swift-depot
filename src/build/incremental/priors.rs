//! Narrow reader for the Swift driver's DDEP 1.6 build record. The layout
//! follows ModuleDependencyGraph.swift in swift-driver. Reject different
//! abbreviations, versions and record orders before exposing any offsets.
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) struct Input<'a> {
    pub path: &'a Path,
    pub modified: SystemTime,
    pub status_byte: usize,
}

struct Bits<'a> {
    bytes: &'a [u8],
    bit: usize,
}

impl<'a> Bits<'a> {
    fn take(&mut self, width: usize) -> Option<u32> {
        let offset = self.bit % 8;
        let n = (offset + width).div_ceil(8);
        let mut word = [0; 8];
        word[..n].copy_from_slice(self.bytes.get(self.bit / 8..)?.get(..n)?);
        self.bit += width;
        Some((u64::from_le_bytes(word) >> offset & ((1 << width) - 1)) as u32)
    }

    fn var(&mut self, width: usize) -> Option<usize> {
        let mut value = 0u64;
        for shift in (0..32).step_by(width - 1) {
            value |= u64::from(self.take(width - 1)?) << shift;
            if self.take(1)? == 0 {
                return Some(u32::try_from(value).ok()? as usize);
            }
        }
        None
    }

    // LLVM blobs have a VBR6 length, with both ends aligned to a word.
    fn blob(&mut self) -> Option<&'a [u8]> {
        let n = self.var(6)?;
        let start = self.bit.div_ceil(32) * 4;
        let bytes = self.bytes.get(start..)?.get(..n)?;
        self.bit = (start + n).div_ceil(4) * 32;
        Some(bytes)
    }

    fn timestamp(&mut self) -> Option<SystemTime> {
        let secs = u64::from(self.take(32)?) | (u64::from(self.take(32)?) << 32);
        let ns = self.take(32)?;
        (ns < 1_000_000_000).then_some(())?;
        UNIX_EPOCH.checked_add(Duration::new(secs, ns))
    }

    fn schema(&mut self) -> Option<()> {
        // Each abbreviation starts with a literal record ID. Check the
        // operands too, especially the position and width of input status.
        #[derive(Clone, Copy)]
        enum Field {
            Fixed(usize),
            Var(usize),
            Blob,
        }
        use Field::*;
        let key = [Fixed(3), Fixed(1), Var(13), Var(13)];
        let fields: &[(usize, &[Field])] = &[
            (1, &[Fixed(16), Fixed(16), Fixed(32), Blob]),
            (
                7,
                &[
                    Fixed(32),
                    Fixed(32),
                    Fixed(32),
                    Fixed(32),
                    Fixed(32),
                    Fixed(32),
                    Fixed(32),
                    Blob,
                ],
            ),
            (
                8,
                &[Fixed(32), Fixed(32), Fixed(32), Fixed(3), Var(13), Blob],
            ),
            (2, &[key[0], key[1], key[2], key[3], Var(13), Var(13)]),
            (3, &key),
            (4, &[Var(13)]),
            (5, &[Var(13), Var(13), Blob]),
            (6, &[Blob]),
            (9, &[Var(13), Var(13)]),
        ];
        for &(id, fields) in fields {
            (self.take(8)? == 2
                && self.var(5)? == fields.len() + 1
                && self.take(1)? == 1
                && self.var(8)? == id)
                .then_some(())?;
            for &field in fields {
                (self.take(1)? == 0).then_some(())?;
                let kind = self.take(3)?;
                match field {
                    Fixed(n) if kind == 1 && self.var(5)? == n => (),
                    Var(n) if kind == 2 && self.var(5)? == n => (),
                    Blob if kind == 5 => (),
                    _ => return None,
                }
            }
        }
        Some(())
    }
}

// Only a *fully* replayed module in a newly created private build qualifies.
// The dependency graph after the build record is opaque and stays untouched.
pub(super) fn replayed(
    bytes: &[u8],
    started: SystemTime,
    written: SystemTime,
) -> Option<Vec<Input<'_>>> {
    // DDEP, BLOCKINFO, then the application block (8-bit abbreviation IDs).
    let mut bits = Bits {
        bytes: bytes.strip_prefix(b"DDEP\x01\x08\0\0")?,
        bit: 0,
    };
    let words = bits.take(32)? as usize;
    bits.bit += words * 32;
    (bits.take(32)? == 0x6021).then_some(())?;
    let size = bits.take(32)? as usize * 4;
    let base = 8 + bits.bit / 8;
    let (block, tail) = bytes.get(base..)?.split_at_checked(size)?;
    (tail.is_empty() || tail == [0; 4]).then_some(())?;
    let mut r = Bits {
        bytes: block,
        bit: 0,
    };
    r.schema()?;
    (r.take(8)? == 4 && r.take(16)? == 1 && r.take(16)? == 6).then_some(())?;
    let strings = r.take(32)? as usize;
    (r.blob()?.starts_with(b"Apple Swift version 6.4.")).then_some(())?;
    let mut names = Vec::new();
    for _ in 0..strings {
        (r.take(8)? == 11).then_some(())?;
        names.push(r.blob()?);
    }
    (r.take(8)? == 5).then_some(())?;
    let start = r.timestamp()?;
    let end = r.timestamp()?;
    (started <= start && start <= end && end <= written).then_some(())?;
    let count = r.take(32)? as usize;
    ((2..=strings).contains(&count) && r.blob()?.len() == 64).then_some(())?;
    let mut inputs = Vec::new();
    for _ in 0..count {
        (r.take(8)? == 6).then_some(())?;
        let modified = r.timestamp()?;
        let status_byte = base + r.bit / 8;
        // 1 = needsNonCascadingBuild. Never clear a cascading or new
        // input, or change the driver's decision for a partial replay.
        (r.bit.is_multiple_of(8) && r.take(3)? == 1).then_some(())?;
        let path = Path::new(std::str::from_utf8(names.get(r.var(13)?)?).ok()?);
        (path.is_absolute() && modified <= start && r.blob()?.is_empty()).then_some(())?;
        inputs.push(Input {
            path,
            modified,
            status_byte,
        });
    }
    (r.take(8)? == 7).then_some(inputs)
}
