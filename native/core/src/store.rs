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
//! has confirmed, so a mistaken choice cannot destroy a photo. That holds against
//! any program for a name that was free: the new file never replaces one that
//! appears in the last instant. An existing workspace is checked and replaced under
//! its lock, which other running apps respect. Any other program that writes it
//! between these two steps loses its version.
//!
//! The new file gets the permission bits of the old one. Its extended
//! attributes, access lists and other hard links are not carried over.

use std::{
    collections::HashSet,
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use crate::{
    discovery,
    document::{self, Document, DocumentError, FORMAT, MAX_BYTES, VERSION},
    identity::Revision,
};

/// How long another app may take between checking the target and replacing it.
/// It holds the lock of the target for that time, which is usually a moment.
const PATIENCE: Duration = Duration::from_secs(10);
/// How often the target may turn out to be another file just before the rename.
/// Each time, someone else has finished a save.
const ROUNDS: usize = 100;
/// Files copied through FAT or an archive have times in steps of two seconds.
const SAME_TIME_NS: u64 = 2_000_000_000;
/// Paths that are tried to find out where the media is now.
const SAMPLE: usize = 32;
/// Where the format and version of a file have to appear.
const HEAD: u64 = 4096;
/// Temporary files with fixed names for each target, so that ones left behind
/// by a crash are found and used again instead of piling up.
const TEMPORARIES: u32 = 8;
/// Locking a file that was just created takes far less time than this.
const NEW: Duration = Duration::from_secs(60);
/// Longer than a save needs from taking a name to filling it.
const RESERVED: Duration = Duration::from_secs(1);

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
    // The saved folder needs no proof. Another one does: without it, the files
    // count as missing, and the user can point to them.
    let last = roots.last().map(|root| Evidence::gather(root, &sample));
    let last = last.filter(Evidence::is_proof).unwrap_or_default();
    let others = &roots[..roots.len() - 1];
    let moved = others.iter().find(|root| {
        let found = Evidence::gather(root, &sample);
        found.is_proof() && found.rank() >= last.rank()
    });
    let moved = moved.cloned();
    drop(sample);
    // The path that was saved may lead to the same folder through a link. It is
    // the one that the user knows.
    let saved = roots.last().and_then(|root| root.canonicalize().ok());
    let root = moved.filter(|root| root.canonicalize().ok() != saved);
    Ok(stored.resolve(root))
}

/// How well the files in a folder fit those that a workspace knows. Names prove
/// nothing, because cameras use them again: another folder may well hold other
/// photos called `DSCF0001.JPG`. Nor does the size of uncompressed files, which is
/// the same for all of them.
#[derive(Default)]
struct Evidence {
    /// Files whose size is known, which all of the others are compared to.
    known: usize,
    /// Have the same size and time.
    exact: usize,
    /// Have the same size.
    fits: usize,
    /// Different sizes among those.
    sizes: HashSet<u64>,
}

impl Evidence {
    fn gather(root: &Path, sample: &[(&Path, Option<Revision>)]) -> Self {
        let mut evidence = Self::default();
        for (path, revision) in sample {
            let Some(revision) = revision else { continue };
            evidence.known += 1;
            let Ok(metadata) = fs::symlink_metadata(root.join(path)) else {
                continue;
            };
            let found = discovery::observation(PathBuf::new(), Some(&metadata)).revision;
            let Some(found) = found.filter(|_| metadata.is_file()) else {
                continue;
            };
            if found.size == revision.size {
                let apart = found.modified_ns.abs_diff(revision.modified_ns);
                evidence.exact += usize::from(apart < SAME_TIME_NS);
                evidence.fits += 1;
                evidence.sizes.insert(found.size);
            }
        }
        evidence
    }

    /// Whether these can only be the same files, or copies of them.
    fn is_proof(&self) -> bool {
        let most = |count: usize| 2 * count > self.known;
        most(self.exact) || self.sizes.len() > 1 && most(self.sizes.len())
    }

    fn rank(&self) -> (usize, usize) {
        (self.exact, self.fits)
    }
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
    /// Failing here means that the volume has no hard links.
    Link,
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
    publish(&mut temporary, path, replace, &mut reached)?;

    let synced = reached(Step::SyncFolder).and_then(|()| sync_folder(folder));
    Ok(Saved {
        // From the open file, since the path may already lead to another.
        revision: revision(&temporary.file).ok().flatten(),
        bytes,
        doubt: doubt.or(synced.err()),
    })
}

/// Gives the finished file its name, if whatever has that name may be replaced.
///
/// Nothing ever replaces a file that appears where there was none, whoever makes
/// it. An existing one is replaced under its lock, so that running apps take turns
/// and each sees what the one before it has saved. Other programs do not know
/// about that lock.
fn publish(
    temporary: &mut Temporary,
    path: &Path,
    replace: Replace,
    reached: &mut impl FnMut(Step) -> io::Result<()>,
) -> Result<(), SaveError> {
    let failed = |error| SaveError::Io("replace the file", error);
    for _ in 0..ROUNDS {
        reached(Step::Check).map_err(|error| SaveError::Io("check the existing file", error))?;
        let turn = take_turn(path).map_err(failed)?;
        let exists = check_target(path, replace)?.is_some();
        reached(Step::Rename).map_err(failed)?;
        if exists {
            // Someone may have replaced it while this waited for its turn.
            if turn.as_ref().is_some_and(|turn| !is_same(turn, path)) {
                continue;
            }
            fs::rename(&temporary.path, path).map_err(failed)?;
        } else {
            // Unlike a rename, both of these fail if the name is taken.
            let linked = reached(Step::Link).and_then(|()| fs::hard_link(&temporary.path, path));
            match linked {
                Ok(()) => drop(fs::remove_file(&temporary.path)),
                Err(error) if is_taken(&error) => continue,
                // FAT and some network volumes have no links.
                Err(_) => match File::create_new(path) {
                    Ok(_) => {
                        if let Err(error) = fs::rename(&temporary.path, path) {
                            let _ = fs::remove_file(path);
                            return Err(failed(error));
                        }
                    }
                    Err(error) if is_taken(&error) => continue,
                    Err(error) => return Err(failed(error)),
                },
            }
        }
        temporary.renamed = true;
        // It is the target now, and others may take their turn.
        let _ = temporary.file.unlock();
        return Ok(());
    }
    Err(failed(io::Error::other("other programs keep replacing it")))
}

fn is_taken(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::AlreadyExists
}

/// Locks an existing target until the result is dropped. Without support for locks
/// there is none, and two apps that save at the same instant can overwrite each
/// other.
fn take_turn(path: &Path) -> io::Result<Option<File>> {
    // Opening a pipe would wait for its writer.
    if !fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(None);
    }
    let Ok(file) = File::open(path) else {
        return Ok(None);
    };
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::Error(_)) => return Ok(None),
            Err(TryLockError::WouldBlock) if start.elapsed() > PATIENCE => {
                let reason = "another program is using it";
                return Err(io::Error::new(io::ErrorKind::WouldBlock, reason));
            }
            Err(TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(2)),
        }
    }
}

/// Whether a path still leads to a file that was opened there.
fn is_same(file: &File, path: &Path) -> bool {
    let key = |metadata: io::Result<fs::Metadata>| {
        discovery::observation(PathBuf::new(), metadata.ok().as_ref()).file_key
    };
    let opened = key(file.metadata());
    opened.is_some() && opened == key(fs::symlink_metadata(path))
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
    let start = Instant::now();
    let metadata = loop {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(failed(error)),
        };
        // On a volume without hard links, another save may have just taken the name
        // and be about to fill it.
        let is_waiting = matches!(replace, Replace::Any)
            && metadata.is_file()
            && metadata.len() == 0
            && is_new(&metadata)
            && start.elapsed() < RESERVED;
        if !is_waiting {
            break metadata;
        }
        thread::sleep(Duration::from_millis(2));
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
    // An empty one may have been created just now, and not be locked yet.
    let may_be_starting = || {
        let metadata = file.metadata();
        metadata.map_or(true, |metadata| metadata.len() == 0 && is_new(&metadata))
    };
    if file.try_lock().is_ok() && !may_be_starting() && is_same(&file, path) {
        let _ = fs::remove_file(path);
    }
}

fn is_new(metadata: &fs::Metadata) -> bool {
    let age = metadata.modified().ok().and_then(|at| at.elapsed().ok());
    age.is_none_or(|age| age < NEW)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Asset, Key, Object, Root},
        geometry::{Rect, Turn},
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
                .filter(|name| !name.starts_with("._")) // From macOS on exFAT.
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
                flagged: false,
            });
            document.objects.push(Object {
                key: Key(2 * index + 2),
                asset: Key(2 * index + 1),
                bounds: Rect::new(index as f64, 0.1, 1.0, 1.0),
                settled: true,
                turn: Turn::None,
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

    /// See the test of the same name in [`crate::cache`] for how to run it.
    #[test]
    #[ignore = "needs TMPDIR on a disk of 4 MiB"]
    fn a_full_disk_leaves_the_old_file() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let old = document(5_000, &folder.0);
        save(&old, &path, Replace::Nothing).unwrap();
        let error = save(&document(40_000, &folder.0), &path, Replace::Any).unwrap_err();
        let SaveError::Io(_, error) = error else {
            panic!("{error}")
        };
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert_eq!(load(&path), old);
        assert_eq!(folder.names(), ["a.vmanager"]);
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
    fn a_file_that_appears_just_before_the_rename_is_kept() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let (new, other) = (document(1, &folder.0), document(4, &folder.0));
        let known = save(&new, &path, Replace::Nothing).unwrap().revision;
        // The user asked for a new file, or for one that has been deleted since.
        for (replace, others) in [
            (Replace::Nothing, &b"a photo"[..]),
            (Replace::Known(known.unwrap()), b"a photo"),
            (Replace::Any, b"a photo"),
        ] {
            fs::remove_file(&path).unwrap();
            let result = save_observed(&new, &path, replace, |at| match at {
                Step::Rename => fs::write(&path, others),
                _ => Ok(()),
            });
            let refused = match replace {
                Replace::Nothing => matches!(result, Err(SaveError::Exists)),
                Replace::Known(_) => matches!(result, Err(SaveError::Changed)),
                Replace::Any => matches!(result, Err(SaveError::NotAWorkspace)),
            };
            assert_eq!(fs::read(&path).unwrap(), others, "{replace:?}");
            assert!(refused, "{replace:?}: {result:?}");
            assert_eq!(folder.names(), ["a.vmanager"]);
        }

        // The same without hard links, where the name is taken first.
        for others in [None, Some(&b"a photo"[..])] {
            fs::remove_file(&path).unwrap();
            let result = save_observed(&new, &path, Replace::Nothing, |at| match (at, others) {
                (Step::Link, None) => Err(io::ErrorKind::Unsupported.into()),
                (Step::Link, Some(others)) => {
                    fs::write(&path, others)?;
                    Err(io::ErrorKind::Unsupported.into())
                }
                _ => Ok(()),
            });
            match others {
                None => assert_eq!(load(&path), new),
                Some(others) => {
                    assert!(matches!(result, Err(SaveError::Exists)));
                    assert_eq!(fs::read(&path).unwrap(), others);
                }
            }
            assert_eq!(folder.names(), ["a.vmanager"]);
        }

        // Another workspace may be replaced if the user has agreed to that.
        fs::remove_file(&path).unwrap();
        let mut once = Some(&other);
        save_observed(&new, &path, Replace::Any, |at| {
            if at == Step::Rename
                && let Some(other) = once.take()
            {
                save(other, &path, Replace::Nothing).unwrap();
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(load(&path), new);
        assert_eq!(folder.names(), ["a.vmanager"]);
    }

    /// As on exFAT, where the name is taken by an empty file first.
    #[test]
    fn simultaneous_first_saves_without_hard_links_all_succeed() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let documents: Vec<_> = (1..=6).map(|count| document(count, &folder.0)).collect();
        for round in 0..100 {
            let _ = fs::remove_file(&path);
            let start = std::sync::Barrier::new(documents.len());
            let save = |document| {
                start.wait();
                save_observed(document, &path, Replace::Any, |at| match at {
                    Step::Link => Err(io::ErrorKind::Unsupported.into()),
                    _ => Ok(()),
                })
            };
            std::thread::scope(|scope| {
                for document in &documents {
                    let save = &save;
                    scope.spawn(move || save(document).unwrap());
                }
            });
            assert!(documents.contains(&load(&path)), "round {round}");
            assert_eq!(folder.names(), ["a.vmanager"]);
        }
    }

    #[test]
    fn of_simultaneous_saves_that_know_one_version_only_one_succeeds() {
        let folder = Folder::new();
        let path = folder.0.join("a.vmanager");
        let documents: Vec<_> = (1..=8).map(|count| document(count, &folder.0)).collect();
        for round in 0..100 {
            let _ = fs::remove_file(&path);
            let known = save(&documents[0], &path, Replace::Nothing).unwrap();
            // Both when it is there and when all of them create it again.
            if round % 2 == 1 {
                fs::remove_file(&path).unwrap();
            }
            let known = Replace::Known(known.revision.unwrap());
            let start = std::sync::Barrier::new(documents.len());
            let save = |document| {
                start.wait();
                save(document, &path, known)
            };
            let results: Vec<_> = std::thread::scope(|scope| {
                let save = &save;
                let running: Vec<_> = documents
                    .iter()
                    .map(|document| scope.spawn(move || save(document)))
                    .collect();
                running.into_iter().map(|run| run.join().unwrap()).collect()
            });
            let saved: Vec<_> = (0..results.len()).filter(|&i| results[i].is_ok()).collect();
            assert_eq!(saved.len(), 1, "round {round}: {results:?}");
            assert_eq!(load(&path), documents[saved[0]], "round {round}");
            assert_eq!(folder.names(), ["a.vmanager"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_replaced_during_a_save_gets_nothing() {
        let folder = Folder::new();
        let (project, elsewhere) = (folder.0.join("project"), folder.0.join("elsewhere"));
        for replacement_is_link in [false, true] {
            fs::create_dir(&project).unwrap();
            fs::create_dir(&elsewhere).unwrap();
            let path = project.join("a.vmanager");
            let new = document(1, &project);
            let moved = folder.0.join("moved");
            let result = save_observed(&new, &path, Replace::Nothing, |at| {
                if at == Step::Rename {
                    fs::rename(&project, &moved)?;
                    match replacement_is_link {
                        true => std::os::unix::fs::symlink(&elsewhere, &project)?,
                        false => fs::create_dir(&project)?,
                    }
                }
                Ok(())
            });
            assert!(matches!(result, Err(SaveError::Io(..))), "{result:?}");
            assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
            assert_eq!(fs::read_dir(&project).unwrap().count(), 0);
            assert!(!moved.join("a.vmanager").exists());
            let _ = fs::remove_file(&project);
            let _ = fs::remove_dir(&project);
            fs::remove_dir_all(&moved).unwrap();
            fs::remove_dir(&elsewhere).unwrap();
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
        let photos = |name: &str| {
            fs::create_dir_all(at(name)).unwrap();
            for index in 0..3 {
                let file = File::create(at(name).join(format!("{index}.jpg"))).unwrap();
                file.set_len(index + 1).unwrap();
                file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                    .unwrap();
            }
        };
        let known = |media: &str| {
            let mut document = document(3, &at(media));
            for asset in &mut document.assets {
                let found = crate::survey::look(asset.locator.as_path()).unwrap();
                asset.revision = found.revision;
            }
            document
        };
        photos("project/media");
        let saved = known("project/media");
        save(&saved, &at("project/a.vmanager"), Replace::Nothing).unwrap();
        let root = |path: PathBuf| load(&path).root.unwrap().path;

        // Only the document moved, to a place that has a folder of that name.
        fs::create_dir_all(at("desk/media")).unwrap();
        fs::copy(at("project/a.vmanager"), at("desk/a.vmanager")).unwrap();
        assert_eq!(root(at("desk/a.vmanager")), at("project/media"));
        // Both were copied.
        photos("desk/media");
        assert_eq!(root(at("desk/a.vmanager")), at("desk/media"));
        assert_eq!(root(at("project/a.vmanager")), at("project/media"));
        // A link leads to the same place, so the familiar path is kept.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(at("project"), at("link")).unwrap();
            assert_eq!(root(at("link/a.vmanager")), at("project/media"));
            let linked = known("link/media");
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
