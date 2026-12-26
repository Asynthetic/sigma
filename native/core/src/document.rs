//! The saved form of a workspace.
//!
//! A [`Document`] holds what has to survive a restart and nothing about the
//! running app: no session IDs, volume numbers, jobs or previews. Objects are
//! listed from back to front with their exact bounds, so restoring one never
//! depends on the order in which a folder is read or on the layout algorithm.
//!
//! In a file, paths are relative to the opened folder where possible. That
//! folder is recorded twice, as an absolute path and relative to the document,
//! so that either of them can move. Volume numbers are left out because they
//! change when a disk is connected again; [`Document::volumes`] names the places
//! where disks were mounted instead.
//!
//! [`parse`] treats its input as untrusted. Whatever it accepts can be written
//! again, including unknown fields wherever a map has fields. Values come back
//! equal, not letter by letter: the order of unknown fields and the spelling of
//! numbers can change, and integers beyond 64 bits become floating point.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fmt,
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use serde::{
    Deserialize, Serialize, Serializer,
    ser::{Error, SerializeSeq},
};
use serde_json::{Map, Value};

use crate::{
    geometry::{Point, Rect, Turn},
    identity::{Locator, Revision},
    weigh::{self, Shape},
};

/// First field of every document, which tells it from other JSON files.
pub const FORMAT: &str = "visual-manager-workspace";
pub const VERSION: u64 = 1;
pub const EXTENSION: &str = "vmanager";
/// About ten times the size of a workspace with 100,000 files.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Most assets, and most objects, in one document.
pub const MAX_RECORDS: usize = 1_000_000;
/// Most mount points in one document.
const MAX_VOLUMES: usize = 10_000;
/// Farthest position and largest side. Beyond it, `f64` cannot tell positions
/// apart that differ by less than a thousandth.
pub const MAX_LENGTH: f64 = 1e12;
/// Highest value of the two counters. JSON readers often cannot represent
/// integers beyond 2^53.
const MAX_COUNT: u64 = 1 << 53;
/// Far more slots than files can ever be placed in, and few enough to compute.
const MAX_SLOT: usize = 1 << 36;

/// Text. Anything else in its place is kept until it has been compared with all
/// variants of [`WirePath`], so it counts like an unknown field.
const TEXT: Shape = Shape::Record(&[]);
const PATH: Shape = Shape::Record(&[("bytes", TEXT)]);
/// The fields that [`File`] and what it consists of have. Reading them takes
/// little more memory than their text.
const SHAPE: Shape = Shape::Record(&[
    ("format", Shape::Plain),
    ("version", Shape::Plain),
    ("id", Shape::Plain),
    ("paths", Shape::Plain),
    ("next_key", Shape::Plain),
    ("next_slot", Shape::Plain),
    (
        "view",
        Shape::Record(&[
            ("x", Shape::Plain),
            ("y", Shape::Plain),
            ("zoom", Shape::Plain),
        ]),
    ),
    (
        "root",
        Shape::Record(&[("path", PATH), ("relative", PATH), ("scan", Shape::Plain)]),
    ),
    ("volumes", Shape::List(MAX_VOLUMES, &PATH)),
    (
        "assets",
        Shape::List(
            MAX_RECORDS,
            &Shape::Record(&[
                ("id", Shape::Plain),
                ("path", PATH),
                ("file", Shape::Plain),
                ("size", Shape::Plain),
                ("modified_ns", Shape::Plain),
                ("pixels", Shape::Plain),
                ("flagged", Shape::Plain),
            ]),
        ),
    ),
    (
        "objects",
        Shape::List(
            MAX_RECORDS,
            &Shape::Record(&[
                ("id", Shape::Plain),
                ("asset", Shape::Plain),
                ("x", Shape::Plain),
                ("y", Shape::Plain),
                ("width", Shape::Plain),
                ("height", Shape::Plain),
                ("settled", Shape::Plain),
                ("rotation", Shape::Plain),
            ]),
        ),
    ),
    (
        "links",
        Shape::List(
            MAX_RECORDS,
            &Shape::Record(&[
                ("id", Shape::Plain),
                ("kind", Shape::Plain),
                (
                    "members",
                    Shape::List(
                        MAX_RECORDS,
                        &Shape::Record(&[("asset", Shape::Plain), ("role", Shape::Plain)]),
                    ),
                ),
            ]),
        ),
    ),
]);

/// Fields that this version does not know, kept as they were.
pub type Extra = Map<String, Value>;

/// Tells documents apart. A copied file keeps the ID of its original.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DocumentId(u128);

impl DocumentId {
    pub fn random() -> Self {
        // The standard library seeds each state from the system's random source.
        let half = || u128::from(RandomState::new().hash_one(std::time::SystemTime::now()));
        Self(half() << 64 | half())
    }

    fn parse(text: &str) -> Option<Self> {
        let valid = text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
        valid.then(|| u128::from_str_radix(text, 16).ok().map(Self))?
    }
}

impl fmt::Display for DocumentId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

/// Identifies an asset, an object or a link within one document. All three
/// share one counter, and a key is never used again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Key(pub u64);

/// The folder that asset paths are relative to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    pub path: PathBuf,
    /// Whether opening the workspace looks for new files in it.
    pub scan: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub key: Key,
    pub locator: Locator,
    /// The file as last seen. Evidence for recognizing it, not its identity.
    pub revision: Option<Revision>,
    /// Size of the media as displayed, once known.
    pub pixels: Option<(u32, u32)>,
    /// The user marked it as worth coming back to.
    pub flagged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Object {
    pub key: Key,
    pub asset: Key,
    pub bounds: Rect,
    /// False while the object has the square it was placed in and still takes on
    /// the proportions of its media. True bounds are never adjusted.
    pub settled: bool,
    /// How far the user turned the media, after the orientation that its file
    /// asks for. The bounds are those of the turned media.
    pub turn: Turn,
}

/// Files that belong together, such as the still and the motion part of a Live
/// Photo. The kinds and roles are open: unknown ones are kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub id: Key,
    pub kind: String,
    pub members: Vec<Member>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Member {
    pub asset: Key,
    pub role: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// World position in the middle of the window.
    pub center: Point,
    pub zoom: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub id: DocumentId,
    /// Higher than every key in use.
    pub next_key: u64,
    /// How many places the layout has given out.
    pub next_slot: usize,
    pub view: Option<View>,
    pub root: Option<Root>,
    /// Where the disks that hold the assets were mounted.
    pub volumes: Vec<PathBuf>,
    /// Including ones without an object, which the user removed from the canvas.
    pub assets: Vec<Asset>,
    /// From back to front.
    pub objects: Vec<Object>,
    pub links: Vec<Link>,
    pub extra: Extra,
    pub view_extra: Extra,
    pub root_extra: Extra,
    /// Unknown fields of single assets and objects.
    pub record_extra: HashMap<Key, Extra>,
}

#[derive(Debug)]
pub enum DocumentError {
    /// Not a workspace at all.
    NotAWorkspace,
    /// Written by a later version of the app.
    TooNew(u64),
    TooLarge,
    /// Damaged, with what is wrong.
    Invalid(String),
}

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::NotAWorkspace => f.write_str("this is not a Visual Manager workspace"),
            Self::TooNew(version) => write!(
                f,
                "it was saved by a newer version of Visual Manager (format {version})"
            ),
            Self::TooLarge => f.write_str("it is too large"),
            Self::Invalid(reason) => write!(f, "it is damaged: {reason}"),
        }
    }
}

impl std::error::Error for DocumentError {}

fn invalid(reason: impl fmt::Display) -> DocumentError {
    DocumentError::Invalid(reason.to_string())
}

/// A path as text, or as bytes in hexadecimal when it is not valid UTF-8.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum WirePath<'a> {
    #[serde(borrow)]
    Text(Cow<'a, str>),
    Bytes {
        bytes: String,
    },
}

#[cfg(unix)]
impl<'a> WirePath<'a> {
    fn new(path: &'a Path) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        Ok(match path.to_str() {
            Some(text) => Self::Text(text.into()),
            None => Self::Bytes {
                bytes: path
                    .as_os_str()
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            },
        })
    }

    fn decode(self) -> Result<PathBuf, DocumentError> {
        use std::os::unix::ffi::OsStringExt;
        let bytes = match self {
            Self::Text(text) => text.into_owned().into_bytes(),
            Self::Bytes { bytes } => bytes
                .as_bytes()
                .chunks(2)
                .map(|pair| {
                    let digits = std::str::from_utf8(pair).ok().filter(|text| {
                        text.len() == 2 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })?;
                    u8::from_str_radix(digits, 16).ok()
                })
                .collect::<Option<_>>()
                .ok_or_else(|| invalid("a path is not valid hexadecimal"))?,
        };
        if bytes.is_empty() || bytes.contains(&0) {
            return Err(invalid("a path is empty or contains a zero byte"));
        }
        Ok(std::ffi::OsString::from_vec(bytes).into())
    }
}

/// A path in the form that documents use, for data stored beside them.
pub(crate) fn path_to_json(path: &Path) -> Option<Value> {
    serde_json::to_value(WirePath::new(path).ok()?).ok()
}

pub(crate) fn path_from_json(value: &Value) -> Option<PathBuf> {
    WirePath::deserialize(value).ok()?.decode().ok()
}

/// Paths are Unix paths. Another system needs its own rules and a new value of
/// [`File::paths`].
#[cfg(not(unix))]
impl<'a> WirePath<'a> {
    fn new(_: &'a Path) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn decode(self) -> Result<PathBuf, DocumentError> {
        Err(invalid("its paths belong to another operating system"))
    }
}

/// Enough to decide whether the rest can be read.
#[derive(Deserialize)]
struct Header<'a> {
    #[serde(borrow)]
    format: Option<Cow<'a, str>>,
    version: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct WireRoot<'a> {
    #[serde(borrow)]
    path: WirePath<'a>,
    /// From the folder of the document.
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    relative: Option<WirePath<'a>>,
    scan: bool,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Serialize, Deserialize)]
struct WireView {
    x: f64,
    y: f64,
    zoom: f64,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Serialize, Deserialize)]
struct WireAsset<'a> {
    id: Key,
    /// Relative to the root unless it is absolute.
    #[serde(borrow)]
    path: WirePath<'a>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    modified_ns: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pixels: Option<(u32, u32)>,
    /// Written only when true, so a workspace without flags stays as it was.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    flagged: bool,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Serialize, Deserialize)]
struct WireObject {
    id: Key,
    asset: Key,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    settled: bool,
    /// Clockwise, in degrees. Written only when there is one.
    #[serde(default, skip_serializing_if = "is_zero")]
    rotation: u16,
    #[serde(flatten)]
    extra: Extra,
}

fn is_zero(degrees: &u16) -> bool {
    *degrees == 0
}

/// The lists are read as a whole, but written one record at a time.
#[derive(Serialize, Deserialize)]
struct File<'a, A = Vec<WireAsset<'a>>, O = Vec<WireObject>> {
    #[serde(borrow)]
    format: Cow<'a, str>,
    version: u64,
    #[serde(borrow)]
    id: Cow<'a, str>,
    /// Which rules the paths follow.
    #[serde(borrow)]
    paths: Cow<'a, str>,
    next_key: u64,
    next_slot: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    view: Option<WireView>,
    #[serde(borrow, default, skip_serializing_if = "Option::is_none")]
    root: Option<WireRoot<'a>>,
    #[serde(borrow, default)]
    volumes: Vec<WirePath<'a>>,
    assets: A,
    objects: O,
    #[serde(default)]
    links: Vec<Link>,
    #[serde(flatten)]
    extra: Extra,
}

/// A list whose records are made while it is written.
struct Each<I>(I);

impl<T: Serialize, I: Iterator<Item = io::Result<T>> + Clone> Serialize for Each<I> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut list = serializer.serialize_seq(None)?;
        for record in self.0.clone() {
            list.serialize_element(&record.map_err(S::Error::custom)?)?;
        }
        list.end()
    }
}

/// A document whose folder may have moved since it was saved.
#[derive(Debug)]
pub struct Stored {
    document: Document,
    /// The root as seen from the folder of the document.
    relative: Option<PathBuf>,
    /// Paths in the order of `document.assets`, whose locators are placeholders.
    paths: Vec<PathBuf>,
}

/// Reads and checks a document without touching the filesystem.
pub fn parse(bytes: &[u8]) -> Result<Stored, DocumentError> {
    if bytes.len() as u64 > MAX_BYTES {
        return Err(DocumentError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| DocumentError::NotAWorkspace)?;
    let header: Header = match serde_json::from_str(text) {
        Ok(header) => header,
        // Cut short, but clearly meant to be one.
        Err(error) if text.trim_start().starts_with('{') && text.contains(FORMAT) => {
            return Err(invalid(error));
        }
        Err(_) => return Err(DocumentError::NotAWorkspace),
    };
    if header.format.as_deref() != Some(FORMAT) {
        return Err(DocumentError::NotAWorkspace);
    }
    match header.version {
        Some(VERSION) => {}
        Some(version) if version > VERSION => return Err(DocumentError::TooNew(version)),
        _ => return Err(invalid("it has no valid version")),
    }
    if !weigh::is_bearable(bytes, &SHAPE) {
        return Err(DocumentError::TooLarge);
    }
    let file: File = serde_json::from_str(text).map_err(invalid)?;
    if file.paths != "unix" {
        return Err(invalid("its paths belong to another operating system"));
    }

    let mut record_extra = HashMap::new();
    let mut remember = |key, extra: Extra| {
        if !extra.is_empty() {
            record_extra.insert(key, extra);
        }
    };
    let (mut assets, mut paths) = (Vec::new(), Vec::new());
    let placeholder = Locator::new(PathBuf::new());
    for asset in file.assets {
        paths.push(asset.path.decode()?);
        assets.push(Asset {
            key: asset.id,
            locator: placeholder.clone(),
            revision: asset
                .size
                .zip(asset.modified_ns)
                .map(|(size, modified_ns)| Revision {
                    file: asset.file,
                    size,
                    modified_ns,
                }),
            pixels: asset.pixels,
            flagged: asset.flagged,
        });
        remember(asset.id, asset.extra);
    }
    let mut objects = Vec::with_capacity(file.objects.len());
    for object in file.objects {
        objects.push(Object {
            key: object.id,
            asset: object.asset,
            bounds: Rect::new(object.x, object.y, object.width, object.height),
            settled: object.settled,
            turn: Turn::from_degrees(object.rotation)
                .ok_or_else(|| invalid("an object is turned by no right angle"))?,
        });
        remember(object.id, object.extra);
    }
    let (mut root, mut relative, mut root_extra) = (None, None, Extra::new());
    if let Some(wire) = file.root {
        root_extra = wire.extra;
        relative = wire.relative.map(WirePath::decode).transpose()?;
        root = Some(Root {
            path: wire.path.decode()?,
            scan: wire.scan,
        });
    }
    let (view, view_extra) = file.view.map_or_else(Default::default, |view| {
        let center = Point {
            x: view.x,
            y: view.y,
        };
        let zoom = view.zoom;
        (Some(View { center, zoom }), view.extra)
    });
    let document = Document {
        id: DocumentId::parse(&file.id).ok_or_else(|| invalid("it has no valid ID"))?,
        next_key: file.next_key,
        next_slot: file.next_slot,
        view,
        root,
        volumes: file
            .volumes
            .into_iter()
            .map(WirePath::decode)
            .collect::<Result<_, _>>()?,
        assets,
        objects,
        links: file.links,
        extra: file.extra,
        view_extra,
        root_extra,
        record_extra,
    };
    if document
        .root
        .as_ref()
        .is_none_or(|root| !root.path.is_absolute())
        && (document.root.is_some() || paths.iter().any(|path| !path.is_absolute()))
    {
        return Err(invalid("it does not say which folder its paths start from"));
    }
    document.check()?;
    // Everything that is added later still has to fit below the limits.
    if document.next_key > MAX_COUNT / 2 || document.next_slot > MAX_SLOT / 2 {
        return Err(invalid("a counter is too high"));
    }
    Ok(Stored {
        document,
        relative,
        paths,
    })
}

impl Stored {
    pub fn id(&self) -> DocumentId {
        self.document.id
    }

    /// Where the root may be now, for a document in this folder. The first is
    /// where it would be if both had moved together, the last where it was.
    pub fn roots(&self, folder: &Path) -> Vec<PathBuf> {
        let Some(root) = &self.document.root else {
            return Vec::new();
        };
        let moved = self
            .relative
            .iter()
            .map(|relative| lexical(&folder.join(relative)));
        let mut roots: Vec<_> = moved.chain([root.path.clone()]).collect();
        roots.dedup();
        roots
    }

    /// Some of the paths below the root, spread over all of them, with what
    /// identified their files.
    pub fn sample(&self, count: usize) -> impl Iterator<Item = (&Path, Option<Revision>)> {
        let below = || {
            let files = self.paths.iter().zip(&self.document.assets);
            files.filter(|(path, _)| path.is_relative())
        };
        let step = below().count().div_ceil(count.max(1)).max(1);
        below()
            .step_by(step)
            .map(|(path, asset)| (path.as_path(), asset.revision))
    }

    /// Completes the paths with the folder that they start from. `None` keeps
    /// the one that was saved. Assets that turn out to be one file become one,
    /// which can happen when the folder is now where a single file used to be.
    pub fn resolve(self, root: Option<PathBuf>) -> Document {
        let mut document = self.document;
        if let (Some(current), Some(path)) = (&mut document.root, root) {
            // The disk is somewhere else as well.
            document.volumes.retain(|volume| path.starts_with(volume));
            current.path = path;
        }
        let root = document.root.as_ref().map(|root| root.path.as_path());
        let mut known = HashMap::with_capacity(self.paths.len());
        let mut merged = HashMap::new();
        let mut flagged = HashSet::new();
        let records = &mut document.record_extra;
        let mut paths = self.paths.into_iter();
        document.assets.retain_mut(|asset| {
            let path = paths.next().expect("one path per asset");
            asset.locator = Locator::new(match root {
                Some(root) => root.join(path),
                None => path,
            });
            let first = *known.entry(asset.locator.clone()).or_insert(asset.key);
            if first != asset.key {
                merged.insert(asset.key, first);
                if asset.flagged {
                    flagged.insert(first);
                }
                for (name, value) in records.remove(&asset.key).unwrap_or_default() {
                    let kept = records.entry(first).or_default();
                    kept.entry(name).or_insert(value);
                }
            }
            first == asset.key
        });
        if !merged.is_empty() {
            for asset in &mut document.assets {
                asset.flagged |= flagged.contains(&asset.key);
            }
            let objects = document.objects.iter_mut().map(|object| &mut object.asset);
            let members = document.links.iter_mut().flat_map(|link| &mut link.members);
            for asset in objects.chain(members.map(|member| &mut member.asset)) {
                *asset = merged.get(asset).copied().unwrap_or(*asset);
            }
        }
        document
    }
}

/// Whether an object with these bounds can be written and then read again.
pub fn fits(bounds: Rect) -> bool {
    let Rect {
        origin,
        width,
        height,
    } = bounds;
    let near = |value: f64| value.abs() <= MAX_LENGTH;
    bounds.is_valid() && [origin.x, origin.y, width, height].into_iter().all(near)
}

impl Document {
    pub fn new() -> Self {
        Self {
            id: DocumentId::random(),
            next_key: 1,
            next_slot: 0,
            view: None,
            root: None,
            volumes: Vec::new(),
            assets: Vec::new(),
            objects: Vec::new(),
            links: Vec::new(),
            extra: Extra::new(),
            view_extra: Extra::new(),
            root_extra: Extra::new(),
            record_extra: HashMap::new(),
        }
    }

    /// What both reading and writing insist on, so that a document which was
    /// saved can always be opened.
    pub fn check(&self) -> Result<(), DocumentError> {
        if self.assets.len() > MAX_RECORDS
            || self.objects.len() > MAX_RECORDS
            || self.links.len() > MAX_RECORDS
            || self.volumes.len() > MAX_VOLUMES
            || (self.links.iter()).any(|link| link.members.len() > MAX_RECORDS)
        {
            return Err(DocumentError::TooLarge);
        }
        if self.next_key > MAX_COUNT || self.next_slot > MAX_SLOT {
            return Err(invalid("a counter is too high"));
        }
        let assets: HashSet<_> = self.assets.iter().map(|asset| asset.key).collect();
        let mut keys = assets.clone();
        let objects = self.objects.iter().map(|object| object.key);
        let mut unique = assets.len() == self.assets.len();
        for key in objects.chain(self.links.iter().map(|link| link.id)) {
            unique &= keys.insert(key);
        }
        if !unique {
            return Err(invalid("an ID is used twice"));
        }
        if keys.iter().any(|key| key.0 >= self.next_key) {
            return Err(invalid("an ID is higher than the next one"));
        }
        let is_relative = |root: &Root| !root.path.is_absolute();
        if self.root.as_ref().is_some_and(is_relative) {
            return Err(invalid("it does not say where its folder is"));
        }
        for object in &self.objects {
            if !fits(object.bounds) {
                return Err(invalid(format_args!(
                    "object {} has no valid position or size",
                    object.key.0
                )));
            }
            if !assets.contains(&object.asset) {
                return Err(invalid(format_args!(
                    "object {} refers to an unknown file",
                    object.key.0
                )));
            }
        }
        let members = self.links.iter().flat_map(|link| &link.members);
        if members
            .into_iter()
            .any(|member| !assets.contains(&member.asset))
        {
            return Err(invalid("a link refers to an unknown file"));
        }
        if self
            .assets
            .iter()
            .any(|asset| matches!(asset.pixels, Some((0, _) | (_, 0))))
        {
            return Err(invalid("a file has no valid size in pixels"));
        }
        let near = |value: f64| value.abs() <= MAX_LENGTH;
        if let Some(view) = self.view
            && !(near(view.center.x) && near(view.center.y) && view.zoom > 0.0 && near(view.zoom))
        {
            return Err(invalid("the view has no valid position or zoom"));
        }
        Ok(())
    }

    /// Writes the document as it is to be stored in `folder`.
    pub fn write(&self, folder: &Path, output: &mut impl Write) -> io::Result<()> {
        let refuse = |error: DocumentError| io::Error::new(io::ErrorKind::InvalidData, error);
        self.check().map_err(refuse)?;
        let root = self.root.as_ref().map(|root| root.path.as_path());
        let relative = root.and_then(|root| relative(folder, root));
        let extra = |key| self.record_extra.get(&key).cloned().unwrap_or_default();
        let file = File {
            format: FORMAT.into(),
            version: VERSION,
            id: self.id.to_string().into(),
            paths: "unix".into(),
            next_key: self.next_key,
            next_slot: self.next_slot,
            view: self.view.map(|view| WireView {
                x: view.center.x,
                y: view.center.y,
                zoom: view.zoom,
                extra: self.view_extra.clone(),
            }),
            root: match &self.root {
                Some(root) => Some(WireRoot {
                    path: WirePath::new(&root.path)?,
                    relative: relative.as_deref().map(WirePath::new).transpose()?,
                    scan: root.scan,
                    extra: self.root_extra.clone(),
                }),
                None => None,
            },
            volumes: self
                .volumes
                .iter()
                .map(|volume| WirePath::new(volume))
                .collect::<Result<_, _>>()?,
            assets: Each(self.assets.iter().map(|asset| {
                let path = asset.locator.as_path();
                let below = root.and_then(|root| path.strip_prefix(root).ok());
                let below = below.filter(|path| !path.as_os_str().is_empty());
                Ok(WireAsset {
                    id: asset.key,
                    path: WirePath::new(below.unwrap_or(path))?,
                    file: asset.revision.and_then(|revision| revision.file),
                    size: asset.revision.map(|revision| revision.size),
                    modified_ns: asset.revision.map(|revision| revision.modified_ns),
                    pixels: asset.pixels,
                    flagged: asset.flagged,
                    extra: extra(asset.key),
                })
            })),
            objects: Each(self.objects.iter().map(|object| {
                Ok(WireObject {
                    id: object.key,
                    asset: object.asset,
                    x: object.bounds.origin.x,
                    y: object.bounds.origin.y,
                    width: object.bounds.width,
                    height: object.bounds.height,
                    settled: object.settled,
                    rotation: object.turn.degrees(),
                    extra: extra(object.key),
                })
            })),
            links: self.links.clone(),
            extra: self.extra.clone(),
        };
        serde_json::to_writer(output, &file).map_err(io::Error::from)
    }
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

/// The way from one absolute folder to another, if they share more than the
/// root of the filesystem. Links are not resolved, so whoever follows it has to
/// check that it leads to the right place.
fn relative(from: &Path, to: &Path) -> Option<PathBuf> {
    let plain = |path: &Path| {
        let mut parts = path.components();
        parts.next() == Some(Component::RootDir)
            && parts.all(|part| matches!(part, Component::Normal(_)))
    };
    if !plain(from) || !plain(to) {
        return None;
    }
    let shared = from.components().zip(to.components());
    let shared = shared.take_while(|(a, b)| a == b).count();
    if shared < 2 {
        return None;
    }
    let up = from.components().skip(shared).map(|_| Component::ParentDir);
    let path: PathBuf = up.chain(to.components().skip(shared)).collect();
    Some(match path.as_os_str().is_empty() {
        true => ".".into(),
        false => path,
    })
}

/// Resolves `.` and `..` in an absolute path by name only.
fn lexical(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            part => result.push(part),
        }
    }
    result
}
