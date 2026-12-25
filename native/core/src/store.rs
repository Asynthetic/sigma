//! Reads and writes workspace files.
//!
//! [`save`] never changes an existing file in place. It writes a temporary file
//! beside it, makes that durable and renames it over the target:
//!
//! ```text
//! create ─▶ write ─▶ sync ─▶ check target ─▶ rename ─▶ sync folder
//! └──────── failure: target untouched ─────┘ └─ target is the new file ─┘
//! ```
//!
//! An error from [`save`] therefore always means that the target is as it was.
//! Once the rename has happened, the save has succeeded. If the folder cannot be
//! synced afterwards, a power failure could still bring the old file back, which
//! [`Saved::doubt`] reports.
//!
//! Only files that begin like a workspace are ever replaced, whatever the user
//! has confirmed, so a mistaken choice cannot destroy a photo. Checking the
//! target and renaming are separate steps: a program that writes the same file
//! within that instant loses its version.
//!
//! The new file gets the permission bits of the old one. Its extended
//! attributes, access lists and other hard links are not carried over.

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::{
    discovery,
    document::{self, Document, DocumentError, FORMAT, MAX_BYTES, VERSION},
    identity::Revision,
};

/// Paths that are tried to find out where the media is now.
const SAMPLE: usize = 32;
/// Where the format and version of a file have to appear.
const HEAD: u64 = 4096;
/// Temporary files with fixed names for each target, so that ones left behind
/// by a crash are found and used again instead of piling up.
const TEMPORARIES: u32 = 8;
/// Locking a file that was just created takes far less time than this.
const NEW: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum LoadError {
    Io(io::Error),
    Document(DocumentError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::Document(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<io::Error> for LoadError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<DocumentError> for LoadError {
    fn from(error: DocumentError) -> Self {
        Self::Document(error)
    }
}

/// The contents of a file with what identifies this version of it.
pub struct Contents {
    /// With links resolved, so that saving replaces the file and not a link.
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub revision: Option<Revision>,
}

/// Reads a file that is meant to hold a workspace of any kind.
pub fn read(path: &Path) -> Result<Contents, LoadError> {
    let path = path.canonicalize()?;
    // Opening a pipe would wait for its writer.
    if !fs::metadata(&path)?.is_file() {
        return Err(DocumentError::NotAWorkspace.into());
    }
    let mut file = File::open(&path)?;
    let revision = revision(&file)?;
    let mut bytes = Vec::new();
    (&mut file).take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(DocumentError::TooLarge.into());
    }
    if self::revision(&file)? != revision {
        return Err(io::Error::other("it is being written").into());
    }
    Ok(Contents {
        path,
        bytes,
        revision,
    })
}

/// Reads a document and finds the folder that its paths start from.
pub fn open(contents: &Contents) -> Result<Document, LoadError> {
    let stored = document::parse(&contents.bytes)?;
    let folder = contents.path.parent().unwrap_or(Path::new("/"));
    let roots = stored.roots(folder);
    // Nothing has moved, or nothing can have. This spares a disk that may not
    // answer.
    if roots.len() < 2 {
        return Ok(stored.resolve(None));
    }
    let sample: Vec<_> = stored.sample(SAMPLE).collect();
    // Another folder may well hold other files under the same names, such as
    // IMG_0001.JPG. Names alone decide only between folders that both have no
    // file, or equally many, of the right size.
    let found = |root: &PathBuf| {
        let sizes = sample.iter().filter_map(|(path, size)| {
            let found = fs::symlink_metadata(root.join(path)).ok()?;
            Some(size.is_none_or(|size| size == found.len()))
        });
        sizes.fold((0, 0), |(fits, exists), fit| {
            (fits + usize::from(fit), exists + 1)
        })
    };
    let mut best = ((0, 0), None);
    for root in &roots {
        let found = found(root);
        if found > best.0 {
            best = (found, Some(root.clone()));
        }
    }
    drop(sample);
    // The path that was saved may lead to the same folder through a link. It is
    // the one that the user knows.
    let saved = roots.last().and_then(|root| root.canonicalize().ok());
    let root = best.1.filter(|root| root.canonicalize().ok() != saved);
    Ok(stored.resolve(root))
}

fn revision(file: &File) -> io::Result<Option<Revision>> {
    Ok(discovery::observation(PathBuf::new(), Some(&file.metadata()?)).revision)
}

/// What may be replaced. Files that are not workspaces never are.
#[derive(Clone, Copy, Debug)]
pub enum Replace {
    /// Nothing may exist under this name.
    Nothing,
    /// The version of the file that was opened or saved last. If the file has
    /// been deleted since, it is created again.
    Known(Revision),
    /// Any workspace, because the user has agreed to replace it.
    Any,
}

#[derive(Debug)]
pub enum SaveError {
    /// A file has this name already.
    Exists,
    /// Another program has changed the file since it was opened or saved.
    Changed,
    /// The target exists and is something other than a workspace.
    NotAWorkspace,
    /// The target was written by a later version of the app.
    TooNew(u64),
    Io(&'static str, io::Error),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Exists => f.write_str("a file with this name exists"),
            Self::Changed => f.write_str("another program has changed the file"),
            Self::NotAWorkspace => {
                f.write_str("the existing file is not a Visual Manager workspace")
            }
            Self::TooNew(version) => write!(
                f,
                "the existing file was saved by a newer version of Visual Manager \
                 (format {version})"
            ),
            Self::Io(step, error) => write!(f, "could not {step}: {error}"),
        }
    }
}

impl std::error::Error for SaveError {}

#[derive(Debug)]
pub struct Saved {
    pub revision: Option<Revision>,
    pub bytes: u64,
    /// The file is in place, but might not outlast a power failure.
    pub doubt: Option<io::Error>,
}

/// Points at which a test can fail the save or interfere with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Create,
    Write,
    Sync,
    Check,
    Rename,
    SyncFolder,
}

/// Writes a document to an absolute path. Blocks, so never call it on the main
/// thread. Errors leave the target as it was.
pub fn save(document: &Document, path: &Path, replace: Replace) -> Result<Saved, SaveError> {
    save_observed(document, path, replace, |_| Ok(()))
}

fn save_observed(
    document: &Document,
    path: &Path,
    replace: Replace,
    mut reached: impl FnMut(Step) -> io::Result<()>,
) -> Result<Saved, SaveError> {
    let unusable = || SaveError::Io("use this path", io::ErrorKind::InvalidInput.into());
    let (Some(folder), Some(_)) = (path.parent(), path.file_name()) else {
        return Err(unusable());
    };
    if !path.is_absolute() {
        return Err(unusable());
    }
    // Fails early instead of after writing everything.
    let permissions = check_target(path, replace)?;
    let mut temporary = reached(Step::Create)
        .and_then(|()| Temporary::create(folder, path))
        .map_err(|error| SaveError::Io("create a file in this folder", error))?;
    let write = |temporary: &mut Temporary| {
        reached(Step::Write)?;
        // Before there is anything to read in it.
        if let Some(permissions) = permissions {
            temporary.file.set_permissions(permissions)?;
        }
        let mut output = BufWriter::with_capacity(1 << 20, Bounded(&temporary.file, 0));
        document.write(folder, &mut output)?;
        output.flush()?;
        let bytes = output.get_ref().1;
        drop(output);
        reached(Step::Sync)?;
        // On macOS this also asks the disk to empty its cache, which some network
        // volumes cannot do. Refusing to save there would help nobody.
        let doubt = match temporary.file.sync_all() {
            Err(error) if is_unsupported(&error) => Some(error),
            result => result.map(|()| None)?,
        };
        Ok((bytes, doubt))
    };
    let (bytes, doubt) =
        write(&mut temporary).map_err(|error| SaveError::Io("write the file", error))?;
    reached(Step::Check).map_err(|error| SaveError::Io("check the existing file", error))?;
    check_target(path, replace)?;
    reached(Step::Rename)
        .and_then(|()| fs::rename(&temporary.path, path))
        .map_err(|error| SaveError::Io("replace the file", error))?;
    temporary.renamed = true;

    let synced = reached(Step::SyncFolder).and_then(|()| sync_folder(folder));
    Ok(Saved {
        // From the open file, since the path may already lead to another.
        revision: revision(&temporary.file).ok().flatten(),
        bytes,
        doubt: doubt.or(synced.err()),
    })
}

fn is_unsupported(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
    )
}

#[cfg(unix)]
fn sync_folder(folder: &Path) -> io::Result<()> {
    File::open(folder)?.sync_all()
}

/// Folders cannot be opened as files everywhere.
#[cfg(not(unix))]
fn sync_folder(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Decides whether the target may be replaced, and returns its permissions.
fn check_target(path: &Path, replace: Replace) -> Result<Option<fs::Permissions>, SaveError> {
    let failed = |error| SaveError::Io("check the existing file", error);
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(failed(error)),
    };
    if !metadata.is_file() {
        return Err(SaveError::NotAWorkspace);
    }
    let current = discovery::observation(PathBuf::new(), Some(&metadata)).revision;
    match replace {
        Replace::Nothing => return Err(SaveError::Exists),
        Replace::Known(revision) if current != Some(revision) => return Err(SaveError::Changed),
        Replace::Known(_) => return Ok(Some(metadata.permissions())),
        Replace::Any => {}
    }
    let mut head = Vec::new();
    File::open(path)
        .and_then(|file| file.take(HEAD).read_to_end(&mut head))
        .map_err(failed)?;
    match version(&String::from_utf8_lossy(&head)) {
        Some(version) if version > VERSION => Err(SaveError::TooNew(version)),
        Some(_) => Ok(Some(metadata.permissions())),
        None => Err(SaveError::NotAWorkspace),
    }
}

/// The version that the beginning of a workspace states. Works for one that is
/// damaged further on, which may be replaced.
fn version(head: &str) -> Option<u64> {
    let value = |name: &str| {
        let (_, rest) = head.split_once(&format!("\"{name}\""))?;
        Some(rest.trim_start().strip_prefix(':')?.trim_start())
    };
    let format = head.trim_start().starts_with('{')
        && value("format")?.starts_with(&format!("\"{FORMAT}\""));
    let digits = value("version").filter(|_| format)?;
    let end = digits.find(|c: char| !c.is_ascii_digit())?;
    digits[..end].parse().ok()
}

/// Refuses to write more than can be read again, and counts.
struct Bounded<'a>(&'a File, u64);

impl Write for Bounded<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.1 + bytes.len() as u64 > MAX_BYTES {
            let error = DocumentError::TooLarge;
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, error));
        }
        let count = self.0.write(bytes)?;
        self.1 += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// A file beside the target that disappears unless it was renamed. It stays
/// locked while it is written, which tells it from one left by a crash.
struct Temporary {
    path: PathBuf,
    file: File,
    renamed: bool,
}

impl Temporary {
    fn create(folder: &Path, target: &Path) -> io::Result<Self> {
        let mut hasher = DefaultHasher::new();
        target.file_name().hash(&mut hasher);
        let name = hasher.finish();
        for index in 0..TEMPORARIES {
            let path = folder.join(format!(".vmanager-{name:016x}-{index}.tmp"));
            remove_leftover(&path);
            // Never follows a link or opens an existing file.
            let mut options = OpenOptions::new();
            match options.write(true).create_new(true).open(&path) {
                Ok(file) => {
                    // Someone who looks for leftovers may hold the lock for a
                    // moment. They remove only files with contents, which this
                    // one gets once it is locked. Without support for locks,
                    // leftovers are not cleaned up.
                    let _ = file.lock();
                    file.set_len(1)?;
                    return Ok(Self {
                        path,
                        file,
                        renamed: false,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "too many unfinished saves",
        ))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.renamed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Removes a temporary file whose writer is gone. Only whoever holds its lock
/// may remove it, so a file that another save has just created is safe.
fn remove_leftover(path: &Path) {
    let is_file = |path: &Path| fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    if !is_file(path) {
        return;
    }
    let Ok(file) = File::open(path) else { return };
    let same = || {
        let current =
            discovery::observation(PathBuf::new(), fs::symlink_metadata(path).ok().as_ref());
        let opened = discovery::observation(PathBuf::new(), file.metadata().ok().as_ref());
        current.file_key.is_some() && current.file_key == opened.file_key
    };
    // An empty one may have been created just now, and not be locked yet.
    let is_new = || {
        let Ok(metadata) = file.metadata() else {
            return true;
        };
        let age = metadata.modified().ok().and_then(|at| at.elapsed().ok());
        metadata.len() == 0 && age.is_none_or(|age| age < NEW)
    };
    if file.try_lock().is_ok() && !is_new() && same() {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Asset, Key, Object, Root},
        geometry::Rect,
        identity::Locator,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    const STEPS: [Step; 6] = [
        Step::Create,
        Step::Write,
        Step::Sync,
        Step::Check,
        Step::Rename,
        Step::SyncFolder,
    ];

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "vm-store-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn names(&self) -> Vec<String> {
            let entries = fs::read_dir(&self.0).unwrap();
            let name = |entry: io::Result<fs::DirEntry>| entry.unwrap().file_name();
            let mut names: Vec<_> = entries
                .map(|entry| name(entry).into_string().unwrap())
                .collect();
            names.sort_unstable();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn document(objects: u64, root: &Path) -> Document {
        let mut document = Document::new();
        document.root = Some(Root {
            path: root.into(),
            scan: true,
        });
        document.next_key = 2 * objects + 1;
        for index in 0..objects {
            document.assets.push(Asset {
                key: Key(2 * index + 1),
                locator: Locator::new(root.join(format!("{index}.jpg"))),
                revision: None,
                pixels: None,
            });
            document.objects.push(Object {
                key: Key(2 * index + 2),
                asset: Key(2 * index + 1),
                bounds: Rect::new(index as f64, 0.1, 1.0, 1.0),
                settled: true,
            });
        }
        document
    }

    fn load(path: &Path) -> Document {
        open(&read(path).unwrap()).unwrap()
    }

    fn fail() -> io::Error {
        io::Error::from(io::ErrorKind::StorageFull)
    }

    #[test]
    fn a_failure_before_the_rename_leaves_the_old_file_and_nothing_else() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let (old, new) = (document(3, &folder.0), document(5, &folder.0));
        for exists in [false, true] {
            if exists {
                save(&old, &path, Replace::Nothing).unwrap();
            }
            let (before, names) = (fs::read(&path).ok(), folder.names());
            for failing in STEPS {
                let result = save_observed(&new, &path, Replace::Any, |step| {
                    if step == failing { Err(fail()) } else { Ok(()) }
                });
                if failing == Step::SyncFolder {
                    // The new file is in place, which must not look like a failure.
                    let doubt = result.unwrap().doubt.unwrap();
                    assert_eq!(doubt.kind(), io::ErrorKind::StorageFull);
                    assert_eq!(load(&path), new);
                    assert_eq!(folder.names(), ["a.vmanager"]);
                    fs::remove_file(&path).unwrap();
                    continue;
                }
                assert!(matches!(result, Err(SaveError::Io(..))), "{failing:?}");
                assert_eq!(fs::read(&path).ok(), before, "{failing:?}");
                assert_eq!(folder.names(), names, "{failing:?}");
            }
        }
    }

    #[test]
    fn a_document_that_could_not_be_read_again_is_not_written() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let mut damaged = document(2, &folder.0);
        damaged.objects[1].bounds = Rect::new(f64::NAN, 0., 1., 1.);
        let error = save(&damaged, &path, Replace::Nothing).unwrap_err();
        assert!(error.to_string().contains("object 4"), "{error}");
        assert!(folder.names().is_empty());

        let mut output = Bounded(&File::create(folder.0.join("x")).unwrap(), MAX_BYTES - 3);
        assert!(output.write(b"123").is_ok());
        assert_eq!(
            output.write(b"4").unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn only_workspaces_are_ever_replaced() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let new = document(1, &folder.0);
        let refuse = |replace| save(&new, &path, replace).unwrap_err();
        for media in [&b"\xff\xd8\xff\xe0 a photo"[..], b"", b"{\"items\": []}"] {
            fs::write(&path, media).unwrap();
            assert!(matches!(refuse(Replace::Any), SaveError::NotAWorkspace));
            assert_eq!(fs::read(&path).unwrap(), media);
        }
        let later = format!("{{ \"format\" : \"{FORMAT}\",\n \"version\" : 12 , \"x\": 1}}");
        fs::write(&path, &later).unwrap();
        assert!(matches!(refuse(Replace::Any), SaveError::TooNew(12)));
        assert_eq!(fs::read_to_string(&path).unwrap(), later);

        // A workspace that was cut short can be replaced.
        save(&new, &folder.0.join("b.vmanager"), Replace::Nothing).unwrap();
        let whole = fs::read(folder.0.join("b.vmanager")).unwrap();
        fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        assert!(matches!(refuse(Replace::Nothing), SaveError::Exists));
        save(&new, &path, Replace::Any).unwrap();
        assert_eq!(load(&path), new);

        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(refuse(Replace::Any), SaveError::NotAWorkspace));
        assert_eq!(folder.names(), ["a.vmanager", "b.vmanager"]);
    }

    #[test]
    fn a_file_changed_by_someone_else_is_noticed_at_any_time_before_the_rename() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let (old, new) = (document(1, &folder.0), document(2, &folder.0));
        let mut known = save(&old, &path, Replace::Nothing).unwrap().revision;
        known = save(&old, &path, Replace::Known(known.unwrap()))
            .unwrap()
            .revision;
        assert_eq!(read(&path).unwrap().revision, known);
        let known = Replace::Known(known.unwrap());

        let other = document(4, &folder.0);
        for step in [Step::Create, Step::Sync, Step::Check] {
            save(&old, &path, Replace::Any).unwrap();
            let known = Replace::Known(read(&path).unwrap().revision.unwrap());
            let result = save_observed(&new, &path, known, |at| {
                if at == step {
                    save(&other, &path, Replace::Any).unwrap();
                }
                Ok(())
            });
            assert!(matches!(result, Err(SaveError::Changed)), "{step:?}");
            assert_eq!(load(&path), other);
        }
        assert!(matches!(save(&new, &path, known), Err(SaveError::Changed)));

        // It may also have been deleted, which leaves nothing to protect.
        fs::remove_file(&path).unwrap();
        save(&new, &path, known).unwrap();
        assert_eq!(load(&path), new);
    }

    #[test]
    fn simultaneous_saves_leave_one_complete_file() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let documents: Vec<_> = (1..=6)
            .map(|count| document(count * 50, &folder.0))
            .collect();
        for _ in 0..20 {
            std::thread::scope(|scope| {
                for document in &documents {
                    scope.spawn(|| save(document, &path, Replace::Any).unwrap());
                }
            });
            assert!(documents.contains(&load(&path)));
            assert_eq!(folder.names(), ["a.vmanager"]);
        }
    }

    #[test]
    fn leftovers_of_a_crash_are_replaced_but_never_one_in_use() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let new = document(1, &folder.0);
        for round in 0..3 {
            let mut crashed = Temporary::create(&folder.0, &path).unwrap();
            crashed.file.write_all(b"half").unwrap();
            crashed.renamed = true; // Leaves the file, as if the app had died.
            drop(crashed);
            assert_eq!(folder.names().len(), 1 + usize::from(round > 0));
            save(&new, &path, Replace::Any).unwrap();
            assert_eq!(folder.names(), ["a.vmanager"], "round {round}");
        }

        let mut busy = Temporary::create(&folder.0, &path).unwrap();
        busy.file.write_all(b"in use").unwrap();
        save(&new, &path, Replace::Any).unwrap();
        assert_eq!(fs::read(&busy.path).unwrap(), b"in use");
    }

    #[cfg(unix)]
    #[test]
    fn links_permissions_and_closed_folders_are_respected() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let folder = Folder::new();
        let (path, link) = (folder.0.join("a.vmanager"), folder.0.join("link.vmanager"));
        let new = document(1, &folder.0);
        save(&new, &path, Replace::Nothing).unwrap();
        let mode = |mode| fs::Permissions::from_mode(mode);
        fs::set_permissions(&path, mode(0o640)).unwrap();
        save(&new, &path, Replace::Any).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // A link is not replaced by a file. Opening one leads to its target.
        symlink(&path, &link).unwrap();
        let error = save(&new, &link, Replace::Any).unwrap_err();
        assert!(matches!(error, SaveError::NotAWorkspace));
        assert_eq!(read(&link).unwrap().path, path);

        // A temporary name that is a link is not followed either.
        let bait = Temporary::create(&folder.0, &path).unwrap().path.clone();
        let victim = folder.0.join("victim");
        fs::write(&victim, "untouched").unwrap();
        symlink(&victim, &bait).unwrap();
        save(&new, &path, Replace::Any).unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "untouched");

        let before = fs::read(&path).unwrap();
        fs::set_permissions(&folder.0, mode(0o500)).unwrap();
        let result = save(&new, &path, Replace::Any);
        fs::set_permissions(&folder.0, mode(0o700)).unwrap();
        if let Err(error) = result {
            // Otherwise the test runs as root.
            assert!(matches!(error, SaveError::Io(..)), "{error}");
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }

    #[test]
    fn unusable_paths_are_refused() {
        let new = document(0, Path::new("/x"));
        for path in ["a.vmanager", "/", "", "/no/such/folder/a.vmanager"] {
            let result = save(&new, Path::new(path), Replace::Any);
            assert!(matches!(result, Err(SaveError::Io(..))), "{path}");
        }
        assert!(matches!(read(Path::new("/")), Err(LoadError::Document(_))));
        assert!(matches!(read(Path::new("/no/file")), Err(LoadError::Io(_))));
    }

    #[test]
    fn the_media_is_found_where_most_of_it_is() {
        let folder = Folder::new();
        let at = |name: &str| folder.0.join(name);
        fs::create_dir_all(at("project/media")).unwrap();
        for index in 0..3 {
            fs::write(at(&format!("project/media/{index}.jpg")), "").unwrap();
        }
        let saved = document(3, &at("project/media"));
        save(&saved, &at("project/a.vmanager"), Replace::Nothing).unwrap();
        let root = |path: PathBuf| load(&path).root.unwrap().path;

        // Only the document moved, to a place that has a folder of that name.
        fs::create_dir_all(at("desk/media")).unwrap();
        fs::copy(at("project/a.vmanager"), at("desk/a.vmanager")).unwrap();
        assert_eq!(root(at("desk/a.vmanager")), at("project/media"));
        // Both were copied.
        for index in 0..3 {
            fs::write(at(&format!("desk/media/{index}.jpg")), "").unwrap();
        }
        assert_eq!(root(at("desk/a.vmanager")), at("desk/media"));
        assert_eq!(root(at("project/a.vmanager")), at("project/media"));
        // A link leads to the same place, so the familiar path is kept.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(at("project"), at("link")).unwrap();
            assert_eq!(root(at("link/a.vmanager")), at("project/media"));
            let linked = document(3, &at("link/media"));
            save(&linked, &at("project/b.vmanager"), Replace::Nothing).unwrap();
            assert_eq!(root(at("project/b.vmanager")), at("link/media"));
        }
        // Both were moved.
        fs::rename(at("project"), at("renamed")).unwrap();
        assert_eq!(root(at("renamed/a.vmanager")), at("renamed/media"));
        // Nothing is left, so the path stays what it was.
        fs::remove_dir_all(at("renamed/media")).unwrap();
        assert_eq!(root(at("renamed/a.vmanager")), at("project/media"));
    }
}
