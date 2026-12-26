//! Copies of unsaved work, for the time after a crash.
//!
//! They live in a folder of the app and never touch the file that the user has
//! saved. Each running app keeps one lock file open, and the names of its copies
//! begin with the name of that lock. A copy whose lock is free belongs to an app
//! that ended without saving or discarding it.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};

use crate::{
    document::{self, Document, DocumentId, EXTENSION},
    identity::Revision,
    store::{self, LoadError, Replace, SaveError},
};

/// Copies of earlier sessions that are kept, newest first.
const MOST_ABANDONED: usize = 10;
const OLDEST: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const LOCK: &str = "lock";
/// Stays in the folder. Sessions have other names.
const TURN: &str = "turn.lock";
/// Field of the document that says where it came from.
const FIELD: &str = "recovery";

/// The file that a workspace was opened from or saved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub path: PathBuf,
    /// The version that the unsaved work is based on.
    pub revision: Option<Revision>,
}

/// The recovery folder as used by one running app.
#[derive(Debug)]
pub struct Recovery {
    folder: PathBuf,
    /// Locked for as long as the app runs.
    _lock: File,
    session: String,
    /// The copy that this session has written.
    current: Option<PathBuf>,
}

/// A copy that an earlier session left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Abandoned {
    pub path: PathBuf,
    pub written: SystemTime,
}

impl Recovery {
    /// Prepares the folder and removes copies that are old or too many.
    pub fn open(folder: PathBuf) -> io::Result<Self> {
        create_private(&folder)?;
        let _turn = take_turn(&folder)?;
        let session = DocumentId::random().to_string();
        let lock = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join(&session).with_extension(LOCK))?;
        lock.try_lock().map_err(io::Error::from)?;
        let recovery = Self {
            folder,
            _lock: lock,
            session,
            current: None,
        };
        let now = SystemTime::now();
        for (index, copy) in recovery.ended().into_iter().enumerate() {
            let age = now.duration_since(copy.written).unwrap_or_default();
            if index >= MOST_ABANDONED || age > OLDEST {
                let _ = fs::remove_file(copy.path);
            }
        }
        recovery.remove_unused_locks();
        Ok(recovery)
    }

    /// Replaces the copy of this session.
    pub fn write(
        &mut self,
        mut document: Document,
        origin: Option<&Origin>,
    ) -> Result<(), SaveError> {
        let origin = origin.and_then(|origin| {
            let revision = origin
                .revision
                .map(|revision| json!([revision.file, revision.size, revision.modified_ns]));
            Some(json!({
                "path": document::path_to_json(&origin.path)?,
                "revision": revision,
            }))
        });
        document
            .extra
            .insert(FIELD.into(), origin.unwrap_or(Value::Null));
        let name = format!("{}-{}.{EXTENSION}", self.session, document.id);
        let path = self.folder.join(name);
        // The path of the media stays absolute, since this is not beside it.
        store::save(&document, &path, Replace::Any)?;
        if self.current.as_ref() != Some(&path) {
            self.discard();
        }
        self.current = Some(path);
        Ok(())
    }

    /// Removes the copy of this session, because its contents have been saved
    /// or are not wanted.
    pub fn discard(&mut self) {
        if let Some(path) = self.current.take() {
            let _ = fs::remove_file(path);
        }
    }

    /// Copies of sessions that have ended, newest first.
    pub fn abandoned(&self) -> Vec<Abandoned> {
        match take_turn(&self.folder) {
            Ok(_turn) => self.ended(),
            Err(_) => Vec::new(),
        }
    }

    /// Only for whoever has the [turn](take_turn).
    fn ended(&self) -> Vec<Abandoned> {
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return Vec::new();
        };
        let mut found: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                let session = session_of(&path)?;
                let metadata = entry.metadata().ok().filter(fs::Metadata::is_file)?;
                self.has_ended(session).then_some(Abandoned {
                    path,
                    written: metadata.modified().ok()?,
                })
            })
            .collect();
        found.sort_unstable_by(|a, b| (b.written, &b.path).cmp(&(a.written, &a.path)));
        found
    }

    fn has_ended(&self, session: &str) -> bool {
        if session == self.session {
            return false;
        }
        match File::open(self.folder.join(session).with_extension(LOCK)) {
            Ok(lock) => lock.try_lock().is_ok(),
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    }

    fn remove_unused_locks(&self) {
        let in_use: Vec<_> = self.ended().into_iter().map(|copy| copy.path).collect();
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        for path in entries.map(|entry| entry.path()) {
            let session = path.file_stem().and_then(|stem| stem.to_str());
            if path.extension().is_some_and(|extension| extension == LOCK)
                && let Some(session) = session.filter(|session| is_id(session))
                && !in_use.iter().any(|copy| session_of(copy) == Some(session))
                && self.has_ended(session)
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Waits until no other app creates or examines the locks of sessions, and keeps
/// others from it for as long as the result exists. Without this, a lock could be
/// taken for a free one, and removed, just before its session locks it.
fn take_turn(folder: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    let turn = options.create(true).append(true).open(folder.join(TURN))?;
    turn.lock()?;
    Ok(turn)
}

/// Reads a copy and where its workspace had been saved, if anywhere.
pub fn read(copy: &Abandoned) -> Result<(Document, Option<Origin>), LoadError> {
    let mut document = store::open(&store::read(&copy.path)?)?;
    let origin = document.extra.remove(FIELD).and_then(|origin| {
        let revision = origin["revision"].as_array().and_then(|values| {
            let [file, size, modified_ns] = values.as_slice() else {
                return None;
            };
            Some(Revision {
                file: file.as_u64(),
                size: size.as_u64()?,
                modified_ns: modified_ns.as_i64()?,
            })
        });
        Some(Origin {
            path: document::path_from_json(&origin["path"])?,
            revision,
        })
    });
    Ok((document, origin))
}

/// Removes a copy that the user has recovered and saved, or does not want.
pub fn forget(copy: &Abandoned) {
    let _ = fs::remove_file(&copy.path);
}

/// The session in the name of a copy. Other files are left alone.
fn session_of(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    let (session, document) = name
        .strip_suffix(EXTENSION)?
        .strip_suffix('.')?
        .split_once('-')?;
    (is_id(session) && is_id(document)).then_some(session)
}

fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Paths of private files are nobody else's business.
fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            Self(std::env::temp_dir().join(format!(
                "vm-recovery-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }

        fn open(&self) -> Recovery {
            Recovery::open(self.0.clone()).unwrap()
        }

        /// Without the file that is always there.
        fn count(&self) -> usize {
            let entries = fs::read_dir(&self.0).unwrap().flatten();
            let ours = |name: &str| name != TURN && !name.starts_with("._"); // From macOS on exFAT.
            entries
                .filter(|entry| ours(&entry.file_name().to_string_lossy()))
                .count()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn work_is_offered_only_after_its_session_has_ended() {
        let folder = Folder::new();
        let mut first = folder.open();
        let document = Document::new();
        let origin = Origin {
            path: "/somewhere/a.vmanager".into(),
            revision: Some(Revision {
                file: Some(1),
                size: 2,
                modified_ns: -3,
            }),
        };
        first.write(document.clone(), Some(&origin)).unwrap();
        first.write(document.clone(), Some(&origin)).unwrap();
        assert_eq!(first.abandoned(), [], "its own");
        let second = folder.open();
        assert_eq!(second.abandoned(), [], "still running");

        drop(first); // As if it had crashed: nothing is discarded.
        let found = second.abandoned();
        assert_eq!(found.len(), 1);
        assert_eq!(read(&found[0]).unwrap(), (document, Some(origin)));
        forget(&found[0]);
        assert_eq!(second.abandoned(), []);
        drop(second);
        let third = folder.open();
        assert_eq!(folder.count(), 1, "only the lock of the third session");
        drop(third);
    }

    #[test]
    fn a_session_keeps_one_copy_and_can_discard_it() {
        let folder = Folder::new();
        let mut recovery = folder.open();
        for _ in 0..3 {
            recovery.write(Document::new(), None).unwrap();
            assert_eq!(folder.count(), 2);
        }
        recovery.discard();
        recovery.discard();
        assert_eq!(folder.count(), 1);
    }

    #[test]
    fn old_and_surplus_copies_are_removed_and_other_files_are_not() {
        let folder = Folder::new();
        let mut newest = Vec::new();
        for index in 0..MOST_ABANDONED + 3 {
            let mut recovery = folder.open();
            let document = Document::new();
            newest.push(document.id);
            recovery.write(document, None).unwrap();
            // Two seconds apart, with the first one far too old.
            let age = match index {
                0 => OLDEST + Duration::from_secs(60),
                _ => Duration::from_secs(1000 - 2 * index as u64),
            };
            let path = recovery.current.as_ref().unwrap();
            let file = File::options().write(true).open(path).unwrap();
            file.set_modified(SystemTime::now() - age).unwrap();
        }
        for name in ["notes.txt", "x-y.vmanager", "short.lock"] {
            fs::write(folder.0.join(name), "").unwrap();
        }
        let recovery = folder.open();
        let left = recovery.abandoned();
        let left: Vec<_> = left.iter().map(|copy| read(copy).unwrap().0.id).collect();
        newest.reverse();
        assert_eq!(left, newest[..MOST_ABANDONED]);
        // Ten copies, their locks, the session's own lock and the other files.
        assert_eq!(folder.count(), 2 * MOST_ABANDONED + 1 + 3);
    }

    #[test]
    fn a_damaged_copy_is_an_error_and_not_a_crash() {
        let folder = Folder::new();
        let mut recovery = folder.open();
        recovery.write(Document::new(), None).unwrap();
        let path = recovery.current.clone().unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        drop(recovery);
        let found = folder.open().abandoned();
        assert!(read(&found[0]).is_err());
    }
}
