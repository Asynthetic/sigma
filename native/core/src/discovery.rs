use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Debug, PartialEq, Eq)]
pub enum ScanEnd {
    Exhausted,
    EntryLimit,
    Cancelled,
}

#[derive(Debug)]
pub struct Scan {
    pub files: Vec<PathBuf>,
    pub entry_errors: usize,
    pub skipped_links: usize,
    pub end: ScanEnd,
}

/// Reads at most `max_entries` immediate directory entries. Results are sorted
/// within the scanned subset. Paths stay native and symlink entries are skipped.
pub fn scan(root: &Path, max_entries: usize, cancelled: &AtomicBool) -> io::Result<Scan> {
    let mut result = Scan {
        files: Vec::new(),
        entry_errors: 0,
        skipped_links: 0,
        end: ScanEnd::EntryLimit,
    };
    if cancelled.load(Ordering::Relaxed) {
        result.end = ScanEnd::Cancelled;
        return Ok(result);
    }
    if !fs::symlink_metadata(root)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a directory, without a final-component symlink",
        ));
    }

    let mut entries = fs::read_dir(root)?;
    for _ in 0..max_entries {
        if cancelled.load(Ordering::Relaxed) {
            result.end = ScanEnd::Cancelled;
            break;
        }
        let Some(entry) = entries.next() else {
            result.end = ScanEnd::Exhausted;
            break;
        };
        match entry.and_then(|entry| entry.file_type().map(|kind| (entry, kind))) {
            Ok((entry, kind)) if kind.is_file() => result.files.push(entry.path()),
            Ok((_, kind)) if kind.is_symlink() => result.skipped_links += 1,
            Ok(_) => {}
            Err(_) => result.entry_errors += 1,
        }
    }
    result.files.sort_unstable();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("vm-scan-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scans_only_immediate_regular_files_and_enforces_the_entry_budget() {
        let fixture = Fixture::new();
        let root = &fixture.0;
        fs::create_dir(root.join("nested")).unwrap();
        fs::write(root.join("nested/hidden"), []).unwrap();
        fs::write(root.join("b"), []).unwrap();
        fs::write(root.join("a"), []).unwrap();

        let cancelled = AtomicBool::new(false);
        let complete = scan(root, 10, &cancelled).unwrap();
        assert_eq!(complete.end, ScanEnd::Exhausted);
        assert_eq!(complete.files, [root.join("a"), root.join("b")]);

        let bounded = scan(root, 1, &cancelled).unwrap();
        assert_eq!(bounded.end, ScanEnd::EntryLimit);
        assert!(bounded.files.len() <= 1);
    }

    #[test]
    fn handles_cancellation_and_missing_roots() {
        let fixture = Fixture::new();
        let missing = fixture.0.join("missing");
        let active = AtomicBool::new(false);
        assert_eq!(
            scan(&missing, 10, &active).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            scan(&missing, 10, &cancelled).unwrap().end,
            ScanEnd::Cancelled
        );
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_without_deduplicating_hard_links() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new();
        let root = &fixture.0;
        let path = root.join("original");
        fs::write(&path, []).unwrap();
        fs::hard_link(&path, root.join("alias")).unwrap();
        symlink(&path, root.join("link")).unwrap();
        symlink(root, root.join("cycle")).unwrap();
        let active = AtomicBool::new(false);
        let result = scan(root, 10, &active).unwrap();
        assert_eq!(result.files, [root.join("alias"), path]);
        assert_eq!(result.skipped_links, 2);
        assert_eq!(
            scan(&root.join("cycle"), 10, &active).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn retains_non_utf8_filenames_on_linux() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let fixture = Fixture::new();
        let path = fixture.0.join(OsStr::from_bytes(b"file-\xff"));
        fs::write(&path, []).unwrap();
        assert_eq!(
            scan(&fixture.0, 10, &AtomicBool::new(false)).unwrap().files,
            [path]
        );
    }
}
