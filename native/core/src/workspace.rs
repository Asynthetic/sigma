//! The contents of the canvas, and what may change them.
//!
//! Discovery adds files, the user arranges objects, and [`Workspace::snapshot`]
//! turns the result into a [`Document`]. Only changes made by the user count as
//! edits that have to be saved: files that were found and proportions that were
//! learned come back by themselves the next time.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
};

use crate::{
    canvas::{Canvas, Edit},
    discovery::{Batch, Generation, Progress, ScanEnd},
    document::{self, Document, DocumentId, Extra, Key, Link, Member, Root, View},
    geometry::{Point, Rect, Turn},
    history::{Change, History, State},
    identity::{AssetId, Catalog, Locator, Observation, Reconciled, RelocateError, Revision},
    layout,
    previews::Shown,
    scene::{Object, ObjectId, Scene, Selection},
    survey::{Absence, Finding, Known},
};

/// How far a copy is placed from its original.
const COPY_OFFSET: f64 = 24.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ingestion {
    /// No directory has been opened.
    None,
    Running(Progress),
    Ended(Progress, ScanEnd),
}

/// What an object on the canvas shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placed {
    pub asset: AssetId,
    pub key: Key,
    /// The bounds are final. Until then, the object takes on the proportions of
    /// its media as soon as they are known.
    pub settled: bool,
    /// How far the user turned the media. Other objects of the same asset may show
    /// it another way.
    pub turn: Turn,
}

impl Placed {
    /// What its preview has to show.
    pub fn shown(self) -> Shown {
        Shown {
            asset: self.asset,
            turn: self.turn,
        }
    }
}

/// What [`Workspace::lay_out`] puts on the contact sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sheet {
    /// The selected objects themselves.
    Move,
    /// Further objects of the same assets.
    Copy,
}

/// What is known about the file of an asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// It has not been looked for since the workspace was opened.
    Unchecked,
    Found,
    Absent(Absence),
}

/// The part of an asset that is saved and has no place in the [`Catalog`].
#[derive(Clone, Debug)]
struct Record {
    key: Key,
    revision: Option<Revision>,
    pixels: Option<(u32, u32)>,
    flagged: bool,
    presence: Presence,
}

/// Which objects are shown. Belongs to the session: a workspace opens with all of
/// them, so that nothing seems to be missing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Only those whose asset is flagged.
    Flagged,
}

/// Assets that a batch affected.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub added: Vec<AssetId>,
    /// Now have another file or another path, so previews have to be checked.
    pub changed: Vec<AssetId>,
}

/// The scene, the assets placed in it and the discovery that feeds them.
pub struct Workspace {
    scene: Scene<Placed>,
    catalog: Catalog,
    /// One per asset, in the order of the catalog.
    records: Vec<Record>,
    /// Which objects show an asset.
    placements: BTreeSet<(AssetId, ObjectId)>,
    history: History,
    filter: Filter,
    /// Where the canvas looked before the filter, to return there.
    unfiltered: Option<(Point, f64)>,
    /// How many assets are flagged.
    flagged: usize,
    generation: Option<Generation>,
    ingestion: Ingestion,
    /// See [`Self::exchanged`].
    exchanged: usize,
    /// The same, except that the number of the file has not changed.
    rewritten: usize,
    id: DocumentId,
    next_key: u64,
    next_slot: usize,
    root: Option<Root>,
    volumes: Vec<PathBuf>,
    links: Vec<Link>,
    extra: Extra,
    view_extra: Extra,
    root_extra: Extra,
    record_extra: HashMap<Key, Extra>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            scene: Scene::default(),
            catalog: Catalog::default(),
            records: Vec::new(),
            placements: BTreeSet::new(),
            history: History::default(),
            filter: Filter::All,
            unfiltered: None,
            flagged: 0,
            generation: None,
            ingestion: Ingestion::None,
            exchanged: 0,
            rewritten: 0,
            id: DocumentId::random(),
            next_key: 1,
            next_slot: 0,
            root: None,
            volumes: Vec::new(),
            links: Vec::new(),
            extra: Extra::new(),
            view_extra: Extra::new(),
            root_extra: Extra::new(),
            record_extra: HashMap::new(),
        }
    }
}

impl Workspace {
    /// Replaces the contents for a newly opened directory. Object and asset IDs
    /// from before stay invalid, and only batches from
    /// `generation` are accepted from here on.
    pub fn begin(&mut self, generation: Generation, directory: PathBuf) {
        self.close();
        self.root = Some(Root {
            path: directory,
            scan: true,
        });
        self.resume(generation);
    }

    /// Accepts the batches of `generation` for the present contents.
    pub fn resume(&mut self, generation: Generation) {
        self.generation = Some(generation);
        self.ingestion = Ingestion::Running(Progress::default());
        self.exchanged = 0;
        self.rewritten = 0;
    }

    /// Empties the workspace. IDs stay invalid, and every batch is ignored.
    pub fn close(&mut self) {
        let (mut scene, mut catalog) = (
            std::mem::take(&mut self.scene),
            std::mem::take(&mut self.catalog),
        );
        scene.clear();
        catalog.clear();
        *self = Self {
            scene,
            catalog,
            ..Self::default()
        };
    }

    /// An empty workspace to be filled on another thread and then put in the
    /// place of this one. Its IDs are valid in neither the present contents nor
    /// any that they get in the meantime.
    pub fn successor(&self) -> Self {
        Self {
            scene: self.scene.successor(),
            catalog: self.catalog.successor(),
            ..Self::default()
        }
    }

    /// Replaces the contents with those of a document. IDs from before stay
    /// invalid. No file is looked at: every asset is [`Presence::Unchecked`].
    pub fn restore(&mut self, document: Document) {
        self.close();
        let mut ids = HashMap::with_capacity(document.assets.len());
        self.records.reserve(document.assets.len());
        for asset in document.assets {
            let reconciled = self.catalog.observe(Observation {
                locator: asset.locator,
                file_key: None,
                revision: None,
            });
            // `Stored::resolve` has merged assets with the same path.
            let Reconciled::New { id, .. } = reconciled else {
                continue;
            };
            ids.insert(asset.key, id);
            self.records.push(Record {
                key: asset.key,
                revision: asset.revision,
                pixels: asset.pixels,
                flagged: asset.flagged,
                presence: Presence::Unchecked,
            });
            self.flagged += usize::from(asset.flagged);
        }
        for object in document.objects {
            if let Some(&asset) = ids.get(&object.asset) {
                self.place(
                    object.bounds,
                    Placed {
                        asset,
                        key: object.key,
                        settled: object.settled,
                        turn: object.turn,
                    },
                );
            }
        }
        self.id = document.id;
        self.next_key = document.next_key;
        self.next_slot = document.next_slot;
        self.root = document.root;
        self.volumes = document.volumes;
        self.links = document.links;
        self.extra = document.extra;
        self.view_extra = document.view_extra;
        self.root_extra = document.root_extra;
        self.record_extra = document.record_extra;
    }

    /// Everything that is saved, with the view given by the canvas.
    pub fn snapshot(&self, (center, zoom): (Point, f64)) -> Document {
        let assets = self.catalog.iter().zip(&self.records);
        let keys = |asset| self.records[self.catalog.index(asset).expect("placed")].key;
        Document {
            id: self.id,
            next_key: self.next_key,
            next_slot: self.next_slot,
            view: Some(View { center, zoom }),
            root: self.root.clone(),
            volumes: self.volumes.clone(),
            assets: assets
                .map(|((_, asset), record)| document::Asset {
                    key: record.key,
                    locator: asset.locator.clone(),
                    revision: record.revision,
                    pixels: record.pixels,
                    flagged: record.flagged,
                })
                .collect(),
            objects: self
                .scene
                .paint_order()
                .map(|object| document::Object {
                    key: object.payload.key,
                    asset: keys(object.payload.asset),
                    bounds: object.bounds,
                    settled: object.payload.settled,
                    turn: object.payload.turn,
                })
                .collect(),
            links: self.links.clone(),
            extra: self.extra.clone(),
            view_extra: self.view_extra.clone(),
            root_extra: self.root_extra.clone(),
            record_extra: self.record_extra.clone(),
        }
    }

    /// What a survey has to look for.
    pub fn known(&self) -> Vec<Known> {
        let assets = self.catalog.iter().zip(&self.records);
        assets
            .map(|((id, asset), record)| Known {
                id,
                locator: asset.locator.clone(),
                revision: record.revision,
            })
            .collect()
    }

    /// Appends one object per newly observed locator, and takes note of what a
    /// survey found out about known ones. Existing objects keep their IDs and
    /// positions. A batch from any other generation, or one arriving after the
    /// end, changes nothing and returns `None`.
    pub fn apply(&mut self, batch: Batch) -> Option<Applied> {
        if self.generation != Some(batch.generation)
            || !matches!(self.ingestion, Ingestion::Running(_))
        {
            return None;
        }
        let mut applied = Applied::default();
        for finding in batch.findings {
            self.note(finding, &mut applied);
        }
        let mut slots = self.free_slots(batch.observations.len()).into_iter();
        for observation in batch.observations {
            let revision = observation.revision;
            match self.catalog.observe(observation) {
                Reconciled::New { id, .. } => {
                    let key = self.new_key();
                    self.records.push(Record {
                        key,
                        revision,
                        pixels: None,
                        flagged: false,
                        presence: Presence::Found,
                    });
                    let (index, slot) = slots.next().expect("one per file");
                    self.next_slot = index + 1;
                    let key = self.new_key();
                    self.place(
                        slot,
                        Placed {
                            asset: id,
                            key,
                            settled: false,
                            turn: Turn::None,
                        },
                    );
                    applied.added.push(id);
                }
                reconciled @ (Reconciled::Repeated(id) | Reconciled::Replaced(id)) => {
                    let record = self.record_mut(id);
                    record.presence = Presence::Found;
                    record.revision = revision.or(record.revision);
                    if matches!(reconciled, Reconciled::Replaced(_)) {
                        applied.changed.push(id);
                    }
                }
            }
        }
        if !applied.added.is_empty() && self.filter != Filter::All {
            self.hide_others();
        }
        if !batch.volumes.is_empty() {
            self.volumes = batch.volumes;
        }
        self.ingestion = match (batch.end, &self.ingestion) {
            (None, _) => Ingestion::Running(batch.progress),
            // The reader vanished, so the totals received so far are the best known.
            (Some(ScanEnd::Interrupted), Ingestion::Running(progress)) => {
                Ingestion::Ended(progress.clone(), ScanEnd::Interrupted)
            }
            (Some(end), _) => Ingestion::Ended(batch.progress, end),
        };
        Some(applied)
    }

    fn note(&mut self, finding: Finding, applied: &mut Applied) {
        // The user may have pointed the asset to another file since the survey
        // began. What became of the previous one does not matter then.
        let (Finding::Present(id, Observation { locator, .. })
        | Finding::Absent(id, locator, _)
        | Finding::Renamed(id, locator, _)) = &finding;
        let current = self.catalog.get(*id).map(|asset| &asset.locator);
        if current != Some(locator) {
            return;
        }
        match finding {
            Finding::Present(id, observation) => {
                let revision = observation.revision;
                if let Reconciled::Replaced(id) = self.catalog.observe(observation) {
                    applied.changed.push(id);
                }
                let record = self.record_mut(id);
                record.presence = Presence::Found;
                let before = record.revision;
                record.revision = revision.or(before);
                if let Some((old, new)) = before.zip(revision)
                    && old.size != new.size
                    && old.modified_ns != new.modified_ns
                {
                    match old.file == new.file {
                        true => self.rewritten += 1,
                        false => self.exchanged += 1,
                    }
                }
            }
            Finding::Absent(id, _, absence) => {
                self.record_mut(id).presence = Presence::Absent(absence);
            }
            Finding::Renamed(id, _, observation) => {
                let locator = observation.locator.clone();
                // Fails if the user pointed another asset to this file meanwhile.
                if self.catalog.relocate(id, locator).is_ok() {
                    self.note(Finding::Present(id, observation), applied);
                    applied.changed.push(id);
                }
            }
        }
    }

    /// The next places of the layout that no object covers, with their numbers.
    fn free_slots(&self, count: usize) -> Vec<(usize, Rect)> {
        /// Slots are searched this often before skipping everything that exists.
        const ROUNDS: usize = 16;
        let mut free = Vec::with_capacity(count);
        let mut next = self.next_slot;
        for round in 0.. {
            if free.len() == count {
                break;
            }
            if round == ROUNDS {
                let beyond = self.scene.full_extent().and_then(layout::first_slot_beyond);
                next = next.max(beyond.unwrap_or(next));
            }
            let slots: Vec<_> = (next..next + count - free.len())
                .map(|index| (index, layout::slot(index)))
                .collect();
            next += slots.len();
            let area = slots.iter().map(|(_, slot)| *slot).reduce(Rect::union);
            let nearby: Vec<_> = area
                .into_iter()
                .flat_map(|area| self.scene.occupying(area))
                .map(|object| object.bounds)
                .collect();
            // Nothing lies beyond everything, unless that would be too far away.
            let is_free = |slot: &Rect| {
                round >= ROUNDS || !nearby.iter().any(|bounds| bounds.intersects(*slot))
            };
            free.extend(slots.into_iter().filter(|(_, slot)| is_free(slot)));
        }
        free
    }

    fn new_key(&mut self) -> Key {
        self.next_key += 1;
        Key(self.next_key - 1)
    }

    fn place(&mut self, bounds: Rect, placed: Placed) -> ObjectId {
        let id = self.scene.insert(bounds, placed);
        self.placements.insert((placed.asset, id));
        id
    }

    fn record_mut(&mut self, asset: AssetId) -> &mut Record {
        let index = self.catalog.index(asset).expect("an asset of this catalog");
        &mut self.records[index]
    }

    fn record(&self, asset: AssetId) -> Option<&Record> {
        self.records.get(self.catalog.index(asset)?)
    }

    pub fn scene(&self) -> &Scene<Placed> {
        &self.scene
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn ingestion(&self) -> &Ingestion {
        &self.ingestion
    }

    /// Files that the last survey found in their place, with nothing in common with
    /// the ones that were saved but the name. An editor may have written them again,
    /// or another disk may be connected in the place of the first one. Nothing
    /// tells these apart for certain, so the user has to know.
    ///
    /// Disks that were filled in the same order number their files alike. A file
    /// with its old number was probably edited, unless most of them changed.
    pub fn exchanged(&self) -> usize {
        let all = self.exchanged + self.rewritten;
        match self.rewritten > 1 && 2 * all > self.records.len() {
            true => all,
            false => self.exchanged,
        }
    }

    pub fn root(&self) -> Option<&Root> {
        self.root.as_ref()
    }

    pub fn volumes(&self) -> &[PathBuf] {
        &self.volumes
    }

    pub fn id(&self) -> DocumentId {
        self.id
    }

    pub fn links(&self) -> &[Link] {
        &self.links
    }

    pub fn presence(&self, asset: AssetId) -> Option<Presence> {
        Some(self.record(asset)?.presence)
    }

    /// What was last known about the file of an asset.
    pub fn revision(&self, asset: AssetId) -> Option<Revision> {
        self.record(asset)?.revision
    }

    /// Size of the media of an asset as displayed, once known.
    pub fn pixels(&self, asset: AssetId) -> Option<(u32, u32)> {
        self.record(asset)?.pixels
    }

    pub fn is_flagged(&self, asset: AssetId) -> bool {
        self.record(asset).is_some_and(|record| record.flagged)
    }

    /// How many assets are flagged, also those without an object.
    pub fn flagged(&self) -> usize {
        self.flagged
    }

    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Shows only some of the objects, or all again. Nothing moves, and this is no
    /// edit. The canvas stays where it is if that shows something, and otherwise
    /// goes to what is left. Showing all of them returns to the earlier view.
    pub fn show(&mut self, canvas: &mut Canvas, filter: Filter) {
        if self.filter == filter {
            return;
        }
        self.filter = filter;
        self.hide_others();
        canvas.prune(&self.scene);
        if filter == Filter::All {
            if let Some((center, zoom)) = self.unfiltered.take() {
                canvas.look_at(center, zoom);
            }
            return;
        }
        self.unfiltered = Some(canvas.looks_at());
        let area = canvas.camera().visible_world(canvas.viewport());
        if self.scene.visible(area).next().is_none() {
            canvas.fit_all(&mut self.scene);
        }
    }

    /// Where the user looks when everything is shown, which is what a document keeps.
    pub fn looks_at(&self, canvas: &Canvas) -> (Point, f64) {
        self.unfiltered.unwrap_or_else(|| canvas.looks_at())
    }

    /// Hides what the filter leaves out.
    fn hide_others(&mut self) {
        let (catalog, records) = (&self.catalog, &self.records);
        match self.filter {
            Filter::All => self.scene.hide(|_| false),
            Filter::Flagged => self.scene.hide(|object| {
                let record = catalog.index(object.payload.asset);
                !record.is_some_and(|index| records[index].flagged)
            }),
        }
    }

    /// Flags what the selected objects show, or removes the flag if all of it has
    /// one. All objects of an asset share its flag.
    pub fn toggle_flag(&mut self, canvas: &mut Canvas) -> bool {
        let assets = self.selected_assets(canvas);
        let flagged = assets.iter().all(|&asset| self.is_flagged(asset));
        self.flag(canvas, !flagged)
    }

    /// Sets the flag of everything that the selected objects show. Returns false
    /// if nothing changed. When the filter then hides the whole selection, the
    /// nearest object that is left takes its place, to go on from there.
    pub fn flag(&mut self, canvas: &mut Canvas, flagged: bool) -> bool {
        let mut assets = self.selected_assets(canvas);
        assets.retain(|&asset| self.is_flagged(asset) != flagged);
        if assets.is_empty() {
            return false;
        }
        let selected = canvas.selection().ids().iter().copied();
        let from = self.scene.bounds_of(selected).map(Rect::middle);
        let mut change = Change::Flag { assets, flagged };
        self.apply_change(canvas, &mut change, true);
        self.history.record(change);
        if canvas.selection().ids().is_empty()
            && let Some(from) = from
        {
            canvas.select_nearest(&mut self.scene, from);
        }
        true
    }

    /// What the selected objects show, each once.
    fn selected_assets(&self, canvas: &Canvas) -> Vec<AssetId> {
        let objects = canvas.selection().ids().iter();
        let assets = objects.filter_map(|&id| Some(self.scene.get(id)?.payload.asset));
        let mut assets: Vec<_> = assets.collect();
        assets.sort_unstable();
        assets.dedup();
        assets
    }

    /// The files that could not be found.
    pub fn absent(&self) -> Vec<Known> {
        let is_absent =
            |known: &Known| matches!(self.presence(known.id), Some(Presence::Absent(_)));
        self.known().into_iter().filter(is_absent).collect()
    }

    /// How many assets are absent, for each reason that occurs.
    pub fn absences(&self) -> HashMap<Absence, usize> {
        let mut counts = HashMap::new();
        for record in &self.records {
            if let Presence::Absent(absence) = record.presence {
                *counts.entry(absence).or_default() += 1;
            }
        }
        counts
    }

    /// For moving and resizing objects with [`Canvas`]. Its edits have to be
    /// handed to [`Workspace::commit`] afterwards.
    pub fn scene_mut(&mut self) -> &mut Scene<Placed> {
        &mut self.scene
    }

    /// The objects that show an asset, in order of insertion.
    pub fn objects_of(&self, asset: AssetId) -> impl Iterator<Item = ObjectId> {
        // No asset has an ID between this one and the next.
        let after = self.placements.range((asset, ObjectId::FIRST)..);
        after
            .take_while(move |(of, _)| *of == asset)
            .map(|&(_, id)| id)
    }

    /// Takes note of the size of the media. Objects that still have the square
    /// they were placed in take on its proportions. All others, including those
    /// that the user has resized, stay exactly as they are.
    pub fn learn_size(&mut self, canvas: &mut Canvas, asset: AssetId, width: u32, height: u32) {
        if width == 0 || height == 0 || self.record(asset).is_none() {
            return;
        }
        self.record_mut(asset).pixels = Some((width, height));
        let ids: Vec<_> = self.objects_of(asset).collect();
        for id in ids {
            self.fit(canvas, id);
        }
        // As on the canvas, a size that was settled stays. If that is undone later,
        // `travel` fits the object.
        let is_open = |placed: &Placed| placed.asset == asset && !placed.settled;
        let absent = self.history.absent().filter(|o| is_open(&o.payload));
        let absent: Vec<_> = absent.map(|o| (o.id, o.payload.turn)).collect();
        for (id, turn) in absent {
            let aspect = f64::from(width) / f64::from(height);
            self.history.refit(id, aspect, turn);
        }
    }

    fn fit(&mut self, canvas: &mut Canvas, id: ObjectId) {
        let Some(placed) = self.scene.get(id).map(|object| object.payload) else {
            return;
        };
        let Some((width, height)) = self.pixels(placed.asset).filter(|_| !placed.settled) else {
            return;
        };
        let (across, down) = placed.turn.sides((width, height));
        let shown = f64::from(across) / f64::from(down);
        canvas.resolve_aspect(&mut self.scene, id, shown);
        self.scene.payload_mut(id).expect("just seen").settled = true;
        let aspect = f64::from(width) / f64::from(height);
        self.history.refit(id, aspect, placed.turn);
    }

    /// Records what the user did with the canvas.
    pub fn commit(&mut self, edit: Edit) {
        let mut settled = Vec::new();
        if edit.resized {
            for (id, ..) in &edit.bounds {
                if let Some(placed) = self.scene.payload_mut(*id)
                    && !std::mem::replace(&mut placed.settled, true)
                {
                    settled.push(*id);
                }
            }
        }
        self.history.record(Change::Arrange {
            bounds: edit.bounds,
            raised: edit.raised,
            settled,
            turns: Vec::new(),
        });
    }

    /// Turns each selected object about its own middle, further than it already
    /// is.
    pub fn turn(&mut self, canvas: &mut Canvas, by: Turn) -> bool {
        self.set_turns(canvas, |turn| turn.and(by))
    }

    /// Shows the selected objects the way their files say.
    pub fn turn_back(&mut self, canvas: &mut Canvas) -> bool {
        self.set_turns(canvas, |_| Turn::None)
    }

    fn set_turns(&mut self, canvas: &mut Canvas, turned: impl Fn(Turn) -> Turn) -> bool {
        let (mut bounds, mut turns) = (Vec::new(), Vec::new());
        for &id in canvas.selection().ids() {
            let Some(object) = self.scene.get(id) else {
                continue;
            };
            let (before, after) = (object.payload.turn, turned(object.payload.turn));
            let rect = object.bounds.turned(before.until(after));
            if before != after && document::fits(rect) {
                bounds.push((id, object.bounds, rect));
                turns.push((id, before, after));
            }
        }
        self.arrange(canvas, bounds, turns)
    }

    fn arrange(
        &mut self,
        canvas: &mut Canvas,
        bounds: Vec<(ObjectId, Rect, Rect)>,
        turns: Vec<(ObjectId, Turn, Turn)>,
    ) -> bool {
        if bounds.is_empty() {
            return false;
        }
        let mut change = Change::Arrange {
            bounds,
            raised: None,
            settled: Vec::new(),
            turns,
        };
        self.apply_change(canvas, &mut change, true);
        self.history.record(change);
        true
    }

    /// Puts what is selected on a contact sheet, in the order of the paths, and
    /// shows it. Everything gets the same room and keeps its proportions. The
    /// sheet starts where the selection does, unless it would cover something else
    /// there or be made of copies: then it goes beside all other objects, including
    /// hidden ones. Returns false if that changes nothing.
    pub fn lay_out(&mut self, canvas: &mut Canvas, sheet: Sheet) -> bool {
        let selection = canvas.selection().clone();
        let selected = selection.ids().iter();
        let mut objects: Vec<_> = selected.filter_map(|&id| self.scene.get(id)).collect();
        let Some(frame) = objects.iter().map(|o| o.bounds).reduce(Rect::union) else {
            return false;
        };
        objects.sort_by_cached_key(|object| {
            let asset = self.catalog.get(object.payload.asset);
            let path = asset.map(|asset| asset.locator.as_path().as_os_str().to_owned());
            (path, object.id)
        });
        // The sheet from its own origin. What is not settled fills its place until
        // its proportions are known.
        let mut places: Vec<Rect> = layout::sheet(objects.len()).collect();
        for (place, object) in places.iter_mut().zip(&objects) {
            if object.payload.settled {
                *place = place.fit_aspect(object.bounds.width / object.bounds.height);
            }
        }
        let size = places.iter().copied().reduce(Rect::union);
        let size = size.expect("something is selected");
        let is_other = |id| sheet == Sheet::Copy || !selection.contains(id);
        let is_free = |corner: Point| {
            const GAP: f64 = layout::CAPTION;
            let area = Rect::new(
                corner.x - GAP,
                corner.y - GAP,
                size.width + 2.0 * GAP,
                size.height + 2.0 * GAP,
            );
            let far = [area.origin.x, area.origin.y, area.right(), area.bottom()];
            far.iter().all(|side| side.abs() <= document::MAX_LENGTH)
                && !self.scene.occupying(area).any(|object| is_other(object.id))
        };
        let others = self.scene.objects().iter().filter(|o| is_other(o.id));
        let others = others.map(|object| object.bounds).reduce(Rect::union);
        let beside = others.map(|all| layout::beside(all, frame.origin, size.width, size.height));
        let mut corners = [frame.origin]
            .into_iter()
            .chain(beside.into_iter().flatten());
        let Some(corner) = corners.find(|&corner| is_free(corner)) else {
            return false;
        };
        let delta = Point {
            x: corner.x - size.origin.x,
            y: corner.y - size.origin.y,
        };
        let places = places.into_iter().map(|place| place.translated(delta));
        let changed = match sheet {
            Sheet::Move => {
                let moved = objects.iter().zip(places);
                let mut bounds: Vec<_> = moved
                    .map(|(object, place)| (object.id, object.bounds, place))
                    .collect();
                bounds.sort_unstable_by_key(|&(id, ..)| id);
                // Rounding must not make an edit of laying it out again.
                let near = |a: f64, b: f64| (a - b).abs() < 1e-6;
                let stays = |&(_, a, b): &(_, Rect, Rect)| {
                    near(a.origin.x, b.origin.x)
                        && near(a.origin.y, b.origin.y)
                        && near(a.width, b.width)
                        && near(a.height, b.height)
                };
                !bounds.iter().all(stays) && self.arrange(canvas, bounds, Vec::new())
            }
            Sheet::Copy => {
                let copies = objects.iter().zip(places);
                let copies = copies.map(|(object, place)| (place, object.payload));
                let copies = copies.collect();
                self.add_copies(canvas, copies);
                true
            }
        };
        canvas.show_selection(&mut self.scene);
        changed
    }

    /// Removes objects from the canvas. The files stay where they are, and the
    /// workspace remembers them, so they are not added again as new ones.
    pub fn remove(&mut self, canvas: &mut Canvas) -> bool {
        let selection = canvas.selection().clone();
        if selection.ids().is_empty() {
            return false;
        }
        let raised = self.scene.raised().to_vec();
        let mut change = Change::Presence {
            adds: false,
            ids: selection.ids().to_vec(),
            absent: Vec::new(),
            raised,
        };
        self.apply_change(canvas, &mut change, true);
        self.history.record(change);
        true
    }

    /// Places copies of the selected objects beside them and selects those.
    pub fn duplicate(&mut self, canvas: &mut Canvas) -> bool {
        let offset = Point {
            x: COPY_OFFSET,
            y: COPY_OFFSET,
        };
        let selected = canvas.selection().ids().iter();
        let copies: Vec<_> = selected
            .filter_map(|&id| self.scene.get(id))
            .map(|object| (object.bounds.translated(offset), object.payload))
            .filter(|&(bounds, _)| document::fits(bounds))
            .collect();
        if copies.is_empty() {
            return false;
        }
        self.add_copies(canvas, copies);
        true
    }

    /// Adds objects above all others, each with a key of its own, and selects them.
    fn add_copies(&mut self, canvas: &mut Canvas, copies: Vec<(Rect, Placed)>) {
        let ids: Vec<_> = copies
            .into_iter()
            .map(|(bounds, placed)| {
                let key = self.new_key();
                // What a later version has noted about an object is true of its copy.
                if let Some(extra) = self.record_extra.get(&placed.key).cloned() {
                    self.record_extra.insert(key, extra);
                }
                self.place(bounds, Placed { key, ..placed })
            })
            .collect();
        let copies: Selection = ids.iter().copied().collect();
        self.scene.raise(&copies);
        canvas.select(copies);
        self.history.record(Change::Presence {
            adds: true,
            ids,
            absent: Vec::new(),
            raised: self.scene.raised().to_vec(),
        });
    }

    /// Takes back the latest action. Returns false if there is none.
    pub fn undo(&mut self, canvas: &mut Canvas) -> bool {
        self.travel(canvas, false)
    }

    pub fn redo(&mut self, canvas: &mut Canvas) -> bool {
        self.travel(canvas, true)
    }

    fn travel(&mut self, canvas: &mut Canvas, forward: bool) -> bool {
        let mut history = std::mem::take(&mut self.history);
        let mut touched = Vec::new();
        let step = |change: &mut Change| {
            self.apply_change(canvas, change, forward);
            if let Change::Arrange { settled, .. } = change {
                touched.clone_from(settled);
            }
        };
        let moved = match forward {
            true => history.redo(step),
            false => history.undo(step),
        };
        self.history = history;
        // The size of the media may have become known since then.
        for id in touched {
            self.fit(canvas, id);
        }
        moved
    }

    fn apply_change(&mut self, canvas: &mut Canvas, change: &mut Change, forward: bool) {
        match change {
            Change::Arrange {
                bounds,
                raised,
                settled,
                turns,
            } => {
                for &(id, before, after) in bounds.iter() {
                    self.scene
                        .set_bounds(id, if forward { after } else { before });
                }
                for &id in settled.iter() {
                    if let Some(placed) = self.scene.payload_mut(id) {
                        placed.settled = forward;
                    }
                }
                for &(id, before, after) in turns.iter() {
                    if let Some(placed) = self.scene.payload_mut(id) {
                        placed.turn = if forward { after } else { before };
                    }
                }
                if let Some((before, after)) = raised {
                    let order = if forward { after } else { before };
                    self.scene.set_raised(order.clone());
                }
            }
            Change::Presence {
                adds,
                ids,
                absent,
                raised,
            } => {
                if *adds == forward {
                    let objects = std::mem::take(absent);
                    let placed = objects.iter().map(|o| (o.payload.asset, o.id));
                    self.placements.extend(placed);
                    self.scene.put_back(objects);
                    self.scene.set_raised(raised.clone());
                } else {
                    *absent = self.scene.remove(&ids.iter().copied().collect());
                    for Object { id, payload, .. } in absent {
                        self.placements.remove(&(payload.asset, *id));
                    }
                }
                // What was put back may have been hidden when it was taken out.
                self.hide_others();
                canvas.prune(&self.scene);
            }
            Change::Flag { assets, flagged } => {
                let flagged = *flagged == forward;
                for &asset in assets.iter() {
                    let record = self.record_mut(asset);
                    let before = std::mem::replace(&mut record.flagged, flagged);
                    self.flagged += usize::from(flagged);
                    self.flagged -= usize::from(before);
                }
                if self.filter != Filter::All {
                    self.hide_others();
                    canvas.prune(&self.scene);
                }
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Names the present contents, to tell whether they have been saved.
    pub fn state(&self) -> State {
        self.history.state()
    }

    /// Points an asset to the file that the user says is the right one.
    pub fn relink(&mut self, asset: AssetId, found: Observation) -> Result<(), RelocateError> {
        self.catalog.relocate(asset, found.locator.clone())?;
        self.note(Finding::Present(asset, found), &mut Applied::default());
        self.history.record_permanent();
        Ok(())
    }

    /// Reads another folder from now on, because the user says that the media
    /// has moved there.
    pub fn move_root(&mut self, path: PathBuf) {
        if let Some(root) = &mut self.root {
            root.path = path;
            self.history.record_permanent();
        }
    }

    /// Records that files belong together. Nothing about their objects changes.
    pub fn link(&mut self, kind: &str, members: &[(AssetId, &str)]) -> Option<Key> {
        let members = members.iter().map(|&(asset, role)| {
            Some(Member {
                asset: self.record(asset)?.key,
                role: role.into(),
                extra: Extra::new(),
            })
        });
        let members = members.collect::<Option<_>>()?;
        let id = self.new_key();
        self.links.push(Link {
            id,
            kind: kind.into(),
            members,
            extra: Extra::new(),
        });
        self.history.record_permanent();
        Some(id)
    }

    /// Marks contents that did not come from a saved file as edited.
    pub fn touch(&mut self) {
        self.history.record_permanent();
    }

    /// The locator of the file that an object shows.
    pub fn locator(&self, object: ObjectId) -> Option<&Locator> {
        let asset = self.scene.get(object)?.payload.asset;
        Some(&self.catalog.get(asset)?.locator)
    }
}
