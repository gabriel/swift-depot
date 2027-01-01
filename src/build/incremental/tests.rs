//! Synthetic driver build record. No host paths or binary fixtures checked in.
use super::*;
use serde_json::json;
use std::time::{Duration, UNIX_EPOCH};

fn record(paths: &[PathBuf]) -> Vec<u8> {
    // BLOCKINFO (empty for this test), application block and the nine
    // DDEP 1.6 abbreviation definitions, ending at bit 553 of the block.
    let mut data = b"DDEP\x01\x08\0\0\0\0\0\0\x21\x60\0\0\0\0\0\0".to_vec();
    data.extend([
        0x02, 0x65, 0x80, 0xc0, 0x20, 0x30, 0x08, 0x14, 0x2a, 0x90, 0x1e, 0x08, 0x14, 0x02, 0x85,
        0x40, 0x21, 0x50, 0x08, 0x14, 0x02, 0x85, 0x40, 0xa1, 0x02, 0x27, 0x82, 0x40, 0x21, 0x50,
        0x08, 0x14, 0x32, 0xa8, 0xa9, 0xc0, 0x29, 0x20, 0x43, 0x02, 0x35, 0x6a, 0xd4, 0xa8, 0x09,
        0x94, 0x03, 0x32, 0x24, 0x50, 0xa3, 0x26, 0x20, 0x12, 0x50, 0x13, 0x20, 0x0b, 0xa8, 0x51,
        0x53, 0x01, 0xd1, 0x40, 0x05, 0xc6, 0x04, 0x6a, 0xd4,
    ]);
    let version = b"Apple Swift version 6.4.4";
    data.extend([4 << 1, 1 << 1, 0, 6 << 1, 0]);
    data.extend((paths.len() as u32 * 2).to_le_bytes());
    data.extend([version.len() as u8 * 2, 0]);
    data.extend(version);
    data.resize(data.len().next_multiple_of(4), 0);
    for p in paths {
        let s = p.as_os_str().as_encoded_bytes();
        assert!((32..1024).contains(&s.len()));
        let length = (s.len() as u16 & 31) | 32 | ((s.len() as u16 >> 5) << 6);
        data.push(11);
        data.extend(length.to_le_bytes());
        data.resize(data.len().next_multiple_of(4), 0);
        data.extend(s);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    data.push(5);
    for seconds in [100u64, 110] {
        data.extend(seconds.to_le_bytes());
        data.extend([0; 4]);
    }
    data.extend((paths.len() as u32).to_le_bytes());
    data.extend([0xa0, 0, 0]); // VBR6 length 64
    data.extend([b'a'; 64]);
    for id in 0..paths.len() {
        data.push(6);
        data.extend(80u64.to_le_bytes());
        data.extend([0; 4]);
        data.extend([1 | (id as u8) << 3, 0, 0]);
    }
    data.extend([7, 0, 0, 0]);
    let words = (data.len() / 4 - 5) as u32;
    data[16..20].copy_from_slice(&words.to_le_bytes());
    data
}

fn time(t: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(t)
}

#[test]
fn reject_other_formats_partial_replays_and_invalid_times() {
    let data = record(&[
        "/a/directory/long/enough/to/use/vbr/A.swift".into(),
        "/a/directory/long/enough/to/use/vbr/B.swift".into(),
    ]);
    fn read(bytes: &[u8]) -> Option<Vec<priors::Input<'_>>> {
        priors::replayed(bytes, time(99), time(111))
    }
    let inputs = read(&data).unwrap();
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[1].modified, time(80));
    let status = inputs[1].status_byte;
    for i in 0..data.len() {
        assert!(read(&data[..i]).is_none());
    }
    for (i, value) in [
        (0, 0),
        (20, 0),
        (92, 14),
        (100, 0),
        (status, 8),
        (status, 10),
        (status, 11),
        (status, 0xff),
        (status - 1, 0xff),
    ] {
        let mut other = data.clone();
        other[i] = value;
        assert!(read(&other).is_none(), "byte {i}");
    }
    assert!(priors::replayed(&data, time(101), time(111)).is_none());
    assert!(priors::replayed(&data, time(99), time(109)).is_none());
}

#[test]
fn all_outputs_and_sources_must_match_before_replacing_any_status() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().canonicalize()?;
    let paths = ["First.swift", "Second.swift"].map(|name| dir.join(name));
    let path = dir.join("Kit-primary.priors");
    let mut map = json!({"":{"swift-dependencies":dir.join("Kit-primary.swiftdeps")}});
    for src in &paths {
        fs::File::create(src)?.set_modified(time(80))?;
        map[src.to_str().unwrap()] = json!({
            "object":src.with_extension("o"), "swift-dependencies":src.with_extension("swiftdeps")
        });
        fs::write(src.with_extension("o"), [0xcf, 0xfa, 0xed, 0xfe].repeat(8))?;
    }
    fs::write(
        dir.join("Kit-OutputFileMap.json"),
        serde_json::to_vec(&map)?,
    )?;
    let mut expected = record(&paths);
    fs::write(&path, &expected)?;
    let mtime = path.metadata()?.modified()?;
    let run = || repair(&path, "Kit", time(99));
    let first = paths[0].with_extension("swiftdeps");
    let second = paths[1].with_extension("swiftdeps");
    fs::write(&first, b"DEPS".repeat(8))?;
    assert!(run().is_err());
    std::os::unix::fs::symlink(&first, &second)?;
    assert!(run().is_err());
    fs::remove_file(&second)?;
    fs::write(&second, b"DEPS")?;
    assert!(run().is_err());
    fs::write(&second, b"DEPS".repeat(8))?;
    fs::File::open(&paths[1])?.set_modified(time(90))?;
    assert!(run().is_err());
    assert_eq!(fs::read(&path)?, expected);
    fs::File::open(&paths[1])?.set_modified(time(80))?;
    assert_eq!(run()?, 2);
    assert_eq!(path.metadata()?.modified()?, mtime);
    // Each aligned input record uses 16 bytes. Only bit zero of the two
    // status bytes may change, including for the nonzero path index.
    let end = expected.len();
    expected[end - 23] = 0;
    expected[end - 7] = 8;
    assert_eq!(fs::read(&path)?, expected);
    assert_eq!(run()?, 0);
    Ok(())
}
