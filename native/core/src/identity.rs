//! Session-local asset identity and its reconciliation with filesystem observations.
//!
//! Five identities stay distinct:
//!
//! - [`AssetId`]: the logical asset. Never reused by a [`Catalog`].
//! - [`crate::scene::ObjectId`]: one placement on the canvas, which refers to an asset.
//! - [`Locator`]: where the asset was observed, as a lossless native path.
//! - [`FileKey`]: the platform's optional identity for the file behind a locator.
//! - [`Fingerprint`]: one revision of the file's contents.

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{BTreeSet, HashMap},
    hash::{BuildHasher, Hash, Hasher, RandomState},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AssetId(u64);

/// A native path exactly as observed. It is never canonicalized, case-folded,
/// normalized or converted to UTF-8. Equality follows [`Path`], so it ignores
/// repeated separators and interior `.` components but nothing else.
///
/// The hash is computed once, on the thread that creates the locator. A growing
/// [`Catalog`] would otherwise hash every path again on the UI thread.
#[derive(Clone, Debug)]
pub struct Locator {
    path: Arc<Path>,
    hash: u64,
}

impl PartialEq for Locator {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash && self.path == other.path
    }
}

impl Eq for Locator {}

impl Hash for Locator {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

impl PartialOrd for Locator {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Locator {
    fn cmp(&self, other: &Self) -> Ordering {
        self.path.cmp(&other.path)
    }
}

impl Locator {
    pub fn new(path: PathBuf) -> Self {
        static STATE: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        Self {
            hash: STATE.hash_one(&path),
            path: path.into(),
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Lossy text for presentation. Never use it to address the file.
    pub fn display_name(&self) -> Cow<'_, str> {
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
    }
}

/// Volume and file number reported by the platform. Equal keys mean the same
/// file only among observations made close together: file numbers can be reused
/// after deletion, and some network filesystems synthesize them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileKey {
    pub volume: u64,
    pub file: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub locator: Locator,
    pub file_key: Option<FileKey>,
    pub revision: Option<Revision>,
}

/// What is saved about a file to recognize it later, after a rename for one.
/// It has no volume, because its number changes whenever a disk is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Revision {
    pub file: Option<u64>,
    pub size: u64,
    pub modified_ns: i64,
}

/// Identifies one revision of a file without reading its contents.
///
/// A rewrite that keeps the size within the volume's timestamp resolution goes
/// unnoticed. APFS stores nanoseconds, FAT volumes up to two seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fingerprint {
    pub volume: u64,
    pub file: u64,
    pub size: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
}

#[derive(Debug)]
pub struct Asset {
    pub locator: Locator,
    pub file_key: Option<FileKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reconciled {
    /// First observation of this locator. `same_file_as` names the earliest
    /// known asset with the same file key: a hard link, a differently cased
    /// spelling, or a rename whose old locator has not been retired.
    New {
        id: AssetId,
        same_file_as: Option<AssetId>,
    },
    /// The locator is known and nothing contradicts the previous observation.
    Repeated(AssetId),
    /// The locator is known but now names a different file. The asset keeps its
    /// identity and data derived from the previous file becomes obsolete.
    Replaced(AssetId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelocateError {
    UnknownAsset,
    /// The target locator already belongs to this other asset.
    LocatorInUse(AssetId),
}

/// Maps locators to logical assets. A locator determines identity; a shared
/// file key is reported as evidence and never merges assets by itself.
#[derive(Debug, Default)]
pub struct Catalog {
    /// ID of `assets[0]`. Advances on `clear` so that IDs are never reused.
    first_id: u64,
    assets: Vec<Asset>,
    by_locator: HashMap<Locator, AssetId>,
    by_file: BTreeSet<(FileKey, AssetId)>,
}

impl Catalog {
    pub fn observe(&mut self, observation: Observation) -> Reconciled {
        let Observation {
            locator, file_key, ..
        } = observation;
        if let Some(&id) = self.by_locator.get(&locator) {
            // Losing or gaining metadata is not evidence of a different file.
            let Some(key) = file_key else {
                return Reconciled::Repeated(id);
            };
            let index = self.index(id).expect("indexed asset");
            let previous = self.assets[index].file_key.replace(key);
            if previous == Some(key) {
                return Reconciled::Repeated(id);
            }
            self.by_file.insert((key, id));
            let Some(previous) = previous else {
                return Reconciled::Repeated(id);
            };
            self.by_file.remove(&(previous, id));
            return Reconciled::Replaced(id);
        }

        let same_file_as = file_key.and_then(|key| self.assets_for_file(key).next());
        let id = AssetId(self.first_id + self.assets.len() as u64);
        self.by_locator.insert(locator.clone(), id);
        if let Some(key) = file_key {
            self.by_file.insert((key, id));
        }
        self.assets.push(Asset { locator, file_key });
        Reconciled::New { id, same_file_as }
    }

    /// Records a rename established by the caller, preserving the asset's
    /// identity. An observation alone cannot establish one, because the old
    /// locator may still exist as a hard link.
    pub fn relocate(&mut self, id: AssetId, locator: Locator) -> Result<(), RelocateError> {
        let index = self.index(id).ok_or(RelocateError::UnknownAsset)?;
        match self.by_locator.get(&locator) {
            Some(&owner) if owner != id => return Err(RelocateError::LocatorInUse(owner)),
            _ => {}
        }
        self.by_locator.remove(&self.assets[index].locator);
        self.by_locator.insert(locator.clone(), id);
        self.assets[index].locator = locator;
        Ok(())
    }

    /// Assets currently sharing a file key, in order of first observation.
    pub fn assets_for_file(&self, key: FileKey) -> impl Iterator<Item = AssetId> {
        self.by_file
            .range((key, AssetId(0))..=(key, AssetId(u64::MAX)))
            .map(|&(_, id)| id)
    }

    pub fn id(&self, locator: &Locator) -> Option<AssetId> {
        self.by_locator.get(locator).copied()
    }

    pub fn get(&self, id: AssetId) -> Option<&Asset> {
        self.assets.get(self.index(id)?)
    }

    /// Every asset, in order of first observation.
    pub fn iter(&self) -> impl Iterator<Item = (AssetId, &Asset)> {
        let ids = (self.first_id..).map(AssetId);
        ids.zip(&self.assets)
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }

    /// Forgets every asset. IDs issued earlier stay invalid.
    pub fn clear(&mut self) {
        *self = Self {
            first_id: self.first_id + self.assets.len() as u64,
            ..Self::default()
        };
    }

    /// An empty catalog for later, which shares no ID with this one unless this
    /// one grows by billions of assets until then.
    pub fn successor(&self) -> Self {
        Self {
            first_id: self.first_id + self.assets.len() as u64 + (1 << 32),
            ..Self::default()
        }
    }

    /// Position of an asset in the order of first observation.
    pub(crate) fn index(&self, id: AssetId) -> Option<usize> {
        let index = usize::try_from(id.0.checked_sub(self.first_id)?).ok()?;
        (index < self.assets.len()).then_some(index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(path: &str, file: Option<u64>) -> Observation {
        Observation {
            locator: Locator::new(path.into()),
            file_key: file.map(|file| FileKey { volume: 1, file }),
            revision: None,
        }
    }

    fn new_id(outcome: Reconciled) -> AssetId {
        match outcome {
            Reconciled::New { id, .. } => id,
            other => panic!("expected a new asset, got {other:?}"),
        }
    }

    #[test]
    fn repeated_observations_keep_one_asset_even_when_metadata_comes_and_goes() {
        let mut catalog = Catalog::default();
        let id = new_id(catalog.observe(seen("/a", None)));
        for file in [None, Some(7), Some(7), None, Some(7)] {
            assert_eq!(catalog.observe(seen("/a", file)), Reconciled::Repeated(id));
        }
        assert_eq!(catalog.len(), 1);
    }

    #[test]
    fn replacing_the_file_behind_a_locator_keeps_the_asset() {
        let mut catalog = Catalog::default();
        let id = new_id(catalog.observe(seen("/a", Some(1))));
        assert_eq!(
            catalog.observe(seen("/a", Some(2))),
            Reconciled::Replaced(id)
        );
        let old = FileKey { volume: 1, file: 1 };
        assert_eq!(catalog.assets_for_file(old).count(), 0);
    }

    #[test]
    fn aliases_stay_separate_and_report_the_earliest_asset_that_still_matches() {
        let mut catalog = Catalog::default();
        let first = new_id(catalog.observe(seen("/a", Some(1))));
        let second = Reconciled::New {
            id: AssetId(1),
            same_file_as: Some(first),
        };
        assert_eq!(catalog.observe(seen("/b", Some(1))), second);
        // The first alias now names another file, so the second is the match.
        catalog.observe(seen("/a", Some(2)));
        assert_eq!(
            catalog.observe(seen("/c", Some(1))),
            Reconciled::New {
                id: AssetId(2),
                same_file_as: Some(AssetId(1)),
            }
        );
        // Equal file numbers on another volume are unrelated.
        let mut other = seen("/d", Some(1));
        other.file_key.as_mut().unwrap().volume = 2;
        assert!(matches!(
            catalog.observe(other),
            Reconciled::New {
                same_file_as: None,
                ..
            }
        ));
    }

    #[test]
    fn a_rename_is_reported_as_evidence_and_applied_only_on_request() {
        let mut catalog = Catalog::default();
        let old = new_id(catalog.observe(seen("/old", Some(1))));
        assert_eq!(
            catalog.relocate(old, Locator::new("/new".into())),
            Ok(()),
            "no other asset owns the target"
        );
        assert_eq!(
            catalog.observe(seen("/new", Some(1))),
            Reconciled::Repeated(old)
        );

        let reused = new_id(catalog.observe(seen("/old", Some(9))));
        assert_ne!(reused, old);
        assert_eq!(
            catalog.relocate(old, Locator::new("/old".into())),
            Err(RelocateError::LocatorInUse(reused))
        );
        assert_eq!(
            catalog.relocate(AssetId(99), Locator::new("/x".into())),
            Err(RelocateError::UnknownAsset)
        );
    }

    #[test]
    fn case_differences_are_separate_locators_related_only_by_file_key() {
        let mut catalog = Catalog::default();
        let upper = new_id(catalog.observe(seen("/A.png", Some(1))));
        // A case-insensitive volume resolves both spellings to one file.
        assert!(matches!(
            catalog.observe(seen("/a.png", Some(1))),
            Reconciled::New { same_file_as: Some(id), .. } if id == upper
        ));
        assert!(matches!(
            catalog.observe(seen("/a.PNG", Some(2))),
            Reconciled::New {
                same_file_as: None,
                ..
            }
        ));
    }

    #[test]
    fn clearing_never_reuses_an_asset_id() {
        let mut catalog = Catalog::default();
        let stale = new_id(catalog.observe(seen("/a", None)));
        catalog.clear();
        assert!(catalog.is_empty());
        let current = new_id(catalog.observe(seen("/a", None)));
        assert_ne!(stale, current);
        assert!(catalog.get(stale).is_none());
        assert!(catalog.get(stale).is_none());
        assert!(catalog.get(current).is_some());
    }

    #[test]
    fn equal_paths_have_equal_hashes_whatever_their_spelling() {
        let mut catalog = Catalog::default();
        let id = new_id(catalog.observe(seen("/a/b", None)));
        for spelling in ["/a//b", "/a/./b", "/a/b/"] {
            assert_eq!(
                catalog.observe(seen(spelling, None)),
                Reconciled::Repeated(id)
            );
        }
        // Parent components are not resolved: a link could redirect them.
        assert!(matches!(
            catalog.observe(seen("/a/c/../b", None)),
            Reconciled::New { .. }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn locators_keep_non_utf8_bytes_that_display_names_cannot() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let locator = |bytes: &[u8]| Locator::new(OsStr::from_bytes(bytes).into());
        let (first, second) = (locator(b"/f-\xff"), locator(b"/f-\xfe"));
        assert_eq!(first.display_name(), second.display_name());
        assert_ne!(first, second);
        assert_eq!(first.as_path().as_os_str().as_bytes(), b"/f-\xff");

        let mut catalog = Catalog::default();
        for locator in [first, second] {
            new_id(catalog.observe(Observation {
                locator,
                file_key: None,
                revision: None,
            }));
        }
        assert_eq!(catalog.len(), 2);
    }
}
