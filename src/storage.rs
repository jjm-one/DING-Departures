// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

//! JSON files on the shared volume, written atomically.

use crate::model::Snapshot;
use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    path::Path,
};

/// Where the collector writes the dataset.
pub const DATASET: &str = "/data/board/dataset.json";
/// Where the collector caches the offline timetable.
pub const TIMETABLE: &str = "/data/board/timetable.json";

/// Writes JSON atomically: to a temporary file, flushed, then renamed.
pub fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let temporary = path.with_extension("tmp");
    let file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&temporary)
        .with_context(|| format!("opening {}", temporary.display()))?;
    let mut output = BufWriter::new(file);
    serde_json::to_writer(&mut output, value)?;
    output.flush()?;
    // Make the new contents durable before the rename replaces the old file, so
    // a power cut on the Pi cannot leave an empty or truncated dataset behind.
    output.into_inner()?.sync_all()?;
    fs::rename(temporary, path)?;
    Ok(())
}

/// Identifies one version of a file. Writers replace files by renaming, which
/// gives every version a new inode, so a rewrite is noticed even within the
/// same timestamp tick and at the same size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    /// Last modification time.
    pub modified: std::time::SystemTime,
    /// Size in bytes.
    pub len: u64,
    inode: u64,
}

impl FileStamp {
    /// The stamp of `path`, if it can be read.
    pub fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        Some(Self {
            modified: meta.modified().ok()?,
            len: meta.len(),
            inode: inode(&meta),
        })
    }
}

/// The file's inode; 0 where there are none (the browser build never reads
/// files).
fn inode(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::ino(meta)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        0
    }
}

/// Reads a JSON file.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
}

/// Reads and validates the dataset.
pub fn snapshot(path: &Path) -> Result<Snapshot> {
    let data: Snapshot = read_json(path)?;
    data.validate()?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn directory(name: &str) -> Directory {
        let path = std::env::temp_dir().join(format!("ding-storage-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Directory(path)
    }

    #[test]
    fn writes_are_atomic_and_leave_no_temporary_file() {
        let directory = directory("atomic");
        let path = directory.0.join("value.json");
        write_json(&path, &serde_json::json!({"a": 1})).unwrap();
        write_json(&path, &serde_json::json!({"a": 2})).unwrap();
        let value: serde_json::Value = read_json(&path).unwrap();
        assert_eq!(value["a"], 2);
        let files: Vec<_> = fs::read_dir(&directory.0).unwrap().collect();
        assert_eq!(files.len(), 1, "temporary file left behind");
    }

    #[test]
    fn a_rewrite_changes_the_stamp_even_at_the_same_size() {
        let directory = directory("stamp");
        let path = directory.0.join("value.json");
        assert_eq!(FileStamp::of(&path), None);
        write_json(&path, &serde_json::json!({"a": 1})).unwrap();
        let first = FileStamp::of(&path).unwrap();
        assert_eq!(FileStamp::of(&path), Some(first));
        write_json(&path, &serde_json::json!({"a": 2})).unwrap();
        let second = FileStamp::of(&path).unwrap();
        assert_eq!(first.len, second.len);
        assert_ne!(first, second, "same size, new version");
    }

    #[test]
    fn snapshots_are_validated_on_read() {
        let directory = directory("snapshot");
        let path = directory.0.join("dataset.json");
        assert!(snapshot(&path).is_err(), "missing file");
        fs::write(&path, b"{not json").unwrap();
        assert!(snapshot(&path).is_err(), "invalid JSON");
        fs::write(&path, br#"{"schema":"other"}"#).unwrap();
        assert!(snapshot(&path).is_err(), "wrong schema");
    }
}
