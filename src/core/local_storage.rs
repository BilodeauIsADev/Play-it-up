//! Reads one value from the 0.3.x Electron app's localStorage (Chromium's
//! LevelDB), where it kept the watch history.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// The value the app's `file://` page stored under `key`. `dir` is the `leveldb` folder.
pub fn read(dir: &Path, key: &str) -> Option<String> {
    // Work on a copy: opening a LevelDB replays its log and rewrites files.
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("play-it-up-localstorage-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let out = copy_dir(dir, &tmp).and_then(|()| {
        let opts = rusty_leveldb::Options { create_if_missing: false, ..Default::default() };
        let mut db = rusty_leveldb::DB::open(&tmp, opts).ok()?;
        decode(&db.get(&[b"_file://\x00\x01", key.as_bytes()].concat())?)
    });
    let _ = std::fs::remove_dir_all(&tmp);
    out
}

fn copy_dir(from: &Path, to: &Path) -> Option<()> {
    std::fs::create_dir_all(to).ok()?;
    for e in std::fs::read_dir(from).ok()?.flatten() {
        if e.file_name() != "LOCK" && e.file_type().is_ok_and(|t| t.is_file()) {
            std::fs::copy(e.path(), to.join(e.file_name())).ok()?;
        }
    }
    Some(())
}

/// Chromium marks each value's encoding in its first byte: 0 is UTF-16LE, 1 is Latin-1.
fn decode(v: &[u8]) -> Option<String> {
    match v.split_first()? {
        (0, rest) => String::from_utf16(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).ok(),
        (1, rest) => Some(rest.iter().map(|&b| char::from(b)).collect()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_both_encodings() {
        assert_eq!(decode(b"\x01caf\xe9").as_deref(), Some("café"));
        let utf16: Vec<u8> = "日本 ok".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&[&[0u8][..], &utf16].concat()).as_deref(), Some("日本 ok"));
        assert_eq!(decode(b""), None);
    }

    #[test]
    fn reads_a_leveldb_folder() {
        let dir = std::env::temp_dir().join(format!("play-it-up-ls-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        {
            let mut db = rusty_leveldb::DB::open(&dir, rusty_leveldb::Options::default()).unwrap();
            db.put(b"_file://\x00\x01recent", b"\x01[1]").unwrap();
            db.put(b"_file://\x00\x01recent", b"\x01[2]").unwrap();
            db.flush().unwrap();
        }
        assert_eq!(read(&dir, "recent").as_deref(), Some("[2]"));
        assert_eq!(read(&dir, "missing"), None);
        assert_eq!(read(&dir.join("nope"), "recent"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
