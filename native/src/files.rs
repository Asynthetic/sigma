//! Opening, saving and leaving workspaces.
//!
//! Files are read and written on background threads. At most one question or
//! file panel is on screen, and at most one save runs at a time. Whatever would
//! replace the workspace goes through [`WorkspaceView::leave`], which first deals
//! with unsaved work.

use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{Sender, channel},
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use gpui::{Context, PathPromptOptions, PromptLevel, Task, Window};
use visual_manager_core::{
    document::{Document, DocumentError, EXTENSION},
    geometry::Point,
    history::State,
    identity::{AssetId, Locator, Observation, RelocateError},
    legacy,
    recovery::{self, Abandoned, Origin, Recovery},
    store::{self, LoadError, Replace, SaveError, Saved},
    survey::{self, Known},
    workspace::{Presence, Workspace},
};

use crate::{pictures, platform::TOO_SOON, view::WorkspaceView};

/// Unsaved work is copied this long after the first change that has no copy.
pub const BACKUP_DELAY: Duration = Duration::from_secs(5);

/// Something to do later in the same window, such as what follows once unsaved
/// work is out of the way.
type Then = Box<dyn FnOnce(&mut WorkspaceView, &mut Window, &mut Context<WorkspaceView>)>;

/// The file behind the workspace and what is going on with it.
#[derive(Default)]
pub struct Files {
    file: Option<Origin>,
    /// The contents that need no saving. Without them, the workspace came from a
    /// crash and counts as edited until it is saved.
    saved: Option<State>,
    /// Counts the workspaces of this window, so that a result that arrives late
    /// is not taken for one of the present workspace.
    workspace: u64,
    /// The save in progress and the contents that it writes.
    saving: Option<(State, Task<()>)>,
    /// What to do after the save in progress, in this order.
    next: VecDeque<Next>,
    /// The panel or question on screen.
    asking: Option<Task<()>>,
    /// What waits until the panel or question on screen is gone.
    waiting: VecDeque<Then>,
    opening: Option<Task<()>>,
    keeper: Option<Keeper>,
    /// Copies from sessions that crashed, newest first.
    abandoned: Vec<Abandoned>,
    /// The copy that the workspace was recovered from.
    recovered: Option<Abandoned>,
    /// The contents of the last copy, or of the one being written.
    backed_up: Option<State>,
    /// Why the last copy could not be written.
    unprotected: Option<String>,
    backup: Option<Task<()>>,
    /// Title and edited marker of the window.
    shown: (String, bool),
}

enum Next {
    Save(Target, Option<Then>),
    Leave(Then),
}

/// Where a save goes.
enum Target {
    /// The file that the workspace was opened from.
    Same,
    Other(PathBuf, Replace),
}

/// What a path turned out to be.
enum Opened {
    Folder(PathBuf),
    Workspace(Box<Ready>),
}

/// A workspace that has been read completely and only has to be shown.
pub struct Ready {
    pub workspace: Workspace,
    /// For the survey.
    pub known: Vec<Known>,
    /// Files that may have a preview.
    pub images: HashSet<AssetId>,
    pub name: String,
    view: Look,
    file: Option<Origin>,
    /// What could not be translated from the old app.
    remarks: Vec<String>,
    recovered: Option<Abandoned>,
}

#[derive(Clone, Copy)]
enum Look {
    Center(Point, f64),
    Corner(Point, f64),
    Start,
}

/// Missing files that are in another folder now.
struct Moved {
    from: PathBuf,
    to: PathBuf,
    files: Vec<(AssetId, Observation)>,
    /// The folder of the workspace, if it is not where it was.
    root: Option<PathBuf>,
}

/// Writes copies of unsaved work, in the order in which they are ordered.
struct Keeper {
    orders: Option<Sender<Order>>,
    thread: Option<JoinHandle<()>>,
}

enum Order {
    /// Replaces the copy that the workspace was recovered from, if any. The answer
    /// is sent back.
    Write(
        Box<Document>,
        Option<Origin>,
        Option<Abandoned>,
        Sender<io::Result<()>>,
    ),
    Discard,
}

impl Keeper {
    fn new(mut recovery: Recovery) -> Option<Self> {
        let (sender, orders) = channel();
        let work = move || {
            for order in orders {
                match order {
                    Order::Write(document, origin, replaced, answer) => {
                        let written = recovery.write(*document, origin.as_ref());
                        if let (Ok(()), Some(copy)) = (&written, replaced) {
                            recovery::forget(&copy);
                        }
                        // Nobody listens when the app is about to quit.
                        let _ = answer.send(written.map_err(io::Error::other));
                    }
                    Order::Discard => recovery.discard(),
                }
            }
        };
        let thread = thread::Builder::new().name("vm-recovery".into());
        Some(Self {
            orders: Some(sender),
            thread: Some(thread.spawn(work).ok()?),
        })
    }

    fn order(&self, order: Order) {
        if let Some(orders) = &self.orders {
            // Fails only if the thread has panicked.
            let _ = orders.send(order);
        }
    }
}

impl Drop for Keeper {
    /// Finishes what was ordered. Otherwise the process could end before.
    fn drop(&mut self) {
        self.orders = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Reads whatever is at a path. Blocks, so never call it on the main thread.
fn load(path: &Path, empty: Workspace) -> Result<Opened, LoadError> {
    if fs::metadata(path)?.is_dir() {
        return Ok(Opened::Folder(path.into()));
    }
    let contents = store::read(path)?;
    let name = name_of(path);
    let ready = match store::open(&contents) {
        Err(LoadError::Document(DocumentError::NotAWorkspace)) => {
            let folder = contents.path.parent().unwrap_or(Path::new("/"));
            let import = legacy::import(&contents.bytes, folder)?;
            Ready {
                view: import
                    .corner
                    .map_or(Look::Start, |(corner, zoom)| Look::Corner(corner, zoom)),
                remarks: import.report.describe(),
                ..Ready::new(import.document, name, empty)
            }
        }
        document => Ready {
            file: Some(Origin {
                path: contents.path,
                revision: contents.revision,
            }),
            ..Ready::new(document?, name, empty)
        },
    };
    Ok(Opened::Workspace(Box::new(ready)))
}

fn recover(copy: Abandoned, empty: Workspace) -> Result<Opened, LoadError> {
    let (document, file) = recovery::read(&copy)?;
    let name = file
        .as_ref()
        .map_or("Untitled".into(), |file| name_of(&file.path));
    Ok(Opened::Workspace(Box::new(Ready {
        file,
        recovered: Some(copy),
        ..Ready::new(document, name, empty)
    })))
}

impl Ready {
    fn new(document: Document, name: String, mut workspace: Workspace) -> Self {
        let view = document.view;
        workspace.restore(document);
        let images = workspace.catalog().iter();
        let images = images.filter(|(_, asset)| has_pictures(&asset.locator));
        Self {
            known: workspace.known(),
            images: images.map(|(id, _)| id).collect(),
            workspace,
            name,
            view: view.map_or(Look::Start, |view| Look::Center(view.center, view.zoom)),
            file: None,
            remarks: Vec::new(),
            recovered: None,
        }
    }
}

pub fn has_pictures(locator: &Locator) -> bool {
    pictures::supported(locator.as_path())
}

/// The name of a workspace without its extension.
fn name_of(path: &Path) -> String {
    let name = path.file_stem().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// Whether a path that comes from the command line names a file to open.
pub fn names_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == EXTENSION || extension == "json")
}

impl WorkspaceView {
    pub fn is_edited(&self) -> bool {
        self.files.saved != Some(self.workspace.state())
    }

    pub fn is_saving(&self) -> bool {
        self.files.saving.is_some()
    }

    /// A panel or question is on screen.
    pub fn is_asking(&self) -> bool {
        self.files.asking.is_some()
    }

    /// Something is being read that will replace the workspace.
    pub fn is_opening(&self) -> bool {
        self.files.opening.is_some()
    }

    /// Takes note that another workspace is in the window now.
    pub fn arrived(&mut self, file: Option<Origin>) {
        self.files.workspace += 1;
        self.files.file = file;
        self.files.saved = Some(self.workspace.state());
        self.files.next.clear();
        self.files.waiting.clear();
        self.files.saving = None;
        self.files.opening = None;
        self.files.recovered = None;
        self.files.backed_up = None;
    }

    /// Keeps the title of the window up to date, and a copy of unsaved work.
    pub fn attend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let edited = self.is_edited();
        let name = match self.name.as_str() {
            "" => "Visual Manager",
            name => name,
        };
        if self.files.shown != (name.into(), edited) {
            self.files.shown = (name.into(), edited);
            window.set_window_title(name);
            window.set_window_edited(edited);
            window.set_document_path(self.files.file.as_ref().map(|file| &*file.path));
        }
        // Undone again. The copy would offer work that nobody misses.
        if !edited && self.files.backed_up.is_some() && self.files.saving.is_none() {
            self.discard_copies();
        }
        if edited
            && self.files.backup.is_none()
            && self.files.keeper.is_some()
            && self.files.backed_up != Some(self.workspace.state())
        {
            self.files.backup = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(BACKUP_DELAY).await;
                let _ = view.update(cx, |view, cx| {
                    view.files.backup = None;
                    // Not in the middle of a gesture. The next frame asks again.
                    if view.canvas.is_idle() {
                        view.back_up(cx);
                    }
                    cx.notify();
                });
            }));
        }
    }

    fn back_up(&mut self, cx: &mut Context<Self>) {
        // What is being saved is not safe yet.
        let unsaved = self.is_edited() || self.is_saving();
        let Some(keeper) = self.files.keeper.as_ref().filter(|_| unsaved) else {
            return;
        };
        let document = self
            .workspace
            .snapshot(self.workspace.looks_at(&self.canvas));
        let (origin, recovered) = (self.files.file.clone(), self.files.recovered.clone());
        let (sender, answer) = channel();
        keeper.order(Order::Write(Box::new(document), origin, recovered, sender));
        let state = self.workspace.state();
        self.files.backed_up = Some(state);
        let workspace = self.files.workspace;
        let answer = cx.background_executor().spawn(async move { answer.recv() });
        cx.spawn(async move |view, cx| {
            let Ok(written) = answer.await else { return };
            let _ = view.update(cx, |view, cx| {
                if view.files.workspace != workspace {
                    return;
                }
                match written {
                    Ok(()) => {
                        view.files.unprotected = None;
                        view.files.recovered = None;
                    }
                    Err(error) => {
                        view.files.unprotected = Some(error.to_string());
                        // The next frame starts another attempt.
                        if view.files.backed_up == Some(state) {
                            view.files.backed_up = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Why unsaved work would not survive a crash at the moment, if so.
    pub fn unprotected(&self) -> Option<&str> {
        let reason = self.files.unprotected.as_deref();
        reason.filter(|_| self.is_edited())
    }

    /// Unsaved work has been saved or is not wanted.
    fn discard_copies(&mut self) {
        if let Some(keeper) = &self.files.keeper {
            keeper.order(Order::Discard);
        }
        if let Some(copy) = self.files.recovered.take() {
            recovery::forget(&copy);
        }
        self.files.backed_up = None;
    }

    /// Keeps a copy of unsaved work if the app has to quit without asking, which
    /// happens when macOS logs out.
    pub fn quit(&mut self, cx: &mut Context<Self>) {
        self.release();
        self.back_up(cx);
        self.files.keeper = None;
    }

    /// Copies unsaved work to `folder` from now on, and offers what an earlier
    /// session has left there unless `quietly`.
    pub fn recover_from(
        &mut self,
        folder: PathBuf,
        quietly: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_executor().spawn(async move {
            let recovery = Recovery::open(folder)?;
            let abandoned = recovery.abandoned();
            io::Result::Ok((recovery, abandoned))
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| match result {
                Ok((recovery, abandoned)) => {
                    view.files.keeper = Keeper::new(recovery);
                    view.files.abandoned = abandoned;
                    if !quietly {
                        view.offer_recovery(window, cx);
                    }
                    cx.notify();
                }
                Err(error) => {
                    view.notice = Some(format!("Unsaved work will not survive a crash: {error}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn can_recover(&self) -> bool {
        !self.files.abandoned.is_empty()
    }

    /// Asks what to do with the newest copy from a session that crashed.
    pub fn offer_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(copy) = self.files.abandoned.first().cloned() else {
            return;
        };
        let detail = format!(
            "Visual Manager ended {} without saving it. The files it shows are not affected.",
            ago(copy.written)
        );
        self.ask(
            "Recover the workspace you were working on?",
            &detail,
            &["Recover", "Not Now", "Delete"],
            window,
            cx,
            move |view, answer, window, cx| match answer {
                0 => {
                    let empty = view.workspace.successor();
                    view.open_with(move || recover(copy, empty), window, cx);
                }
                2 => {
                    view.files.abandoned.retain(|other| *other != copy);
                    recovery::forget(&copy);
                    view.offer_recovery(window, cx);
                }
                _ => {}
            },
        );
    }

    /// Does something as soon as no panel or question is on screen.
    fn when_free(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        match self.files.asking {
            Some(_) => self.files.waiting.push_back(then),
            None => then(self, window, cx),
        }
    }

    /// The panel or question on screen is gone, and what it was for is done.
    fn answered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while self.files.asking.is_none()
            && let Some(then) = self.files.waiting.pop_front()
        {
            then(self, window, cx);
        }
        cx.notify();
    }

    /// Shows a question and does something with the number of the answer. Waits
    /// for one that is on screen already.
    fn ask(
        &mut self,
        question: &str,
        detail: &str,
        answers: &[&str],
        window: &mut Window,
        cx: &mut Context<Self>,
        answered: impl FnOnce(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.files.asking.is_some() {
            let (question, detail) = (question.to_owned(), detail.to_owned());
            let answers: Vec<_> = answers.iter().map(|&answer| answer.to_owned()).collect();
            self.files
                .waiting
                .push_back(Box::new(move |view, window, cx| {
                    let answers: Vec<_> = answers.iter().map(String::as_str).collect();
                    view.ask(&question, &detail, &answers, window, cx, answered);
                }));
            return;
        }
        let answer = window.prompt(PromptLevel::Warning, question, Some(detail), answers, cx);
        self.files.asking = Some(cx.spawn_in(window, async move |view, cx| {
            let answer = answer.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.files.asking = None;
                if let Ok(answer) = answer {
                    answered(view, answer, window, cx);
                }
                view.answered(window, cx);
            });
        }));
    }

    pub fn explain(&mut self, what: &str, why: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ask(what, why, &["OK"], window, cx, |_, _, _, _| {});
    }

    /// Goes on with `then` when nothing would be lost by it.
    pub fn leave(&mut self, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.asking.is_some() {
            return;
        }
        self.release();
        // Whether anything is unsaved, and in which file, depends on this save. It
        // was asked for, so it is not cut off either.
        if self.is_saving() {
            let waits = |next: &Next| matches!(next, Next::Leave(_));
            if !self.files.next.iter().any(waits) {
                self.files.next.push_back(Next::Leave(then));
                return;
            }
            let question = format!("“{}” is still being saved", self.name);
            return self.ask(
                &question,
                "The disk may be slow or not answer. The file keeps its previous \
                 contents if it cannot be saved completely.",
                &["Keep Waiting", "Don’t Wait"],
                window,
                cx,
                move |view, answer, window, cx| {
                    if answer == 1 {
                        then(view, window, cx);
                    }
                },
            );
        }
        if !self.is_edited() {
            self.discard_copies();
            return then(self, window, cx);
        }
        let question = format!("Save the changes to “{}”?", self.name);
        self.ask(
            &question,
            "Otherwise they are lost. The files shown are not affected either way.",
            &["Save", "Don’t Save", "Cancel"],
            window,
            cx,
            move |view, answer, window, cx| match answer {
                0 => view.save(Some(then), window, cx),
                1 => {
                    view.files.saved = Some(view.workspace.state());
                    view.leave(then, window, cx);
                }
                _ => {}
            },
        );
    }

    pub fn new_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let empty = |view: &mut Self, _: &mut Window, cx: &mut Context<Self>| view.empty(cx);
        self.leave(Box::new(empty), window, cx);
    }

    /// Lets the user choose a folder, a workspace or a canvas of the old app. Where
    /// a panel cannot offer both, it shows files or folders.
    pub fn choose(&mut self, files: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mixed = cx.can_select_mixed_files_and_dirs();
        let options = PathPromptOptions {
            files: files || mixed,
            directories: !files || mixed,
            multiple: false,
            prompt: Some("Open".into()),
        };
        self.pick(options, window, cx, |view, path, window, cx| {
            view.open_path(path, window, cx);
        });
    }

    fn pick(
        &mut self,
        options: PathPromptOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
        picked: impl FnOnce(&mut Self, PathBuf, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.files.asking.is_some() {
            return;
        }
        let (choice, asked) = (cx.prompt_for_paths(options), Instant::now());
        self.files.asking = Some(cx.spawn_in(window, async move |view, cx| {
            let choice = choice.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.files.asking = None;
                match choice {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            picked(view, path, window, cx);
                        }
                    }
                    Ok(Err(error)) => {
                        view.notice = Some(format!("Could not show the file panel: {error}"));
                    }
                    // Cancelled, or the panel went away.
                    Ok(Ok(None)) | Err(_) => view.explain_no_panel(asked),
                }
                view.answered(window, cx);
            });
        }));
    }

    /// Without this, a command would seem to do nothing at all.
    fn explain_no_panel(&mut self, asked: Instant) {
        if asked.elapsed() < TOO_SOON {
            self.notice = Some(
                "No file panel appeared. The desktop portal may not know the display. \
                 Folders and workspaces can also be opened from the command line."
                    .into(),
            );
        }
    }

    /// Opens a folder, a workspace or a canvas of the old app. The present
    /// workspace stays until the new one has been read.
    pub fn open_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let empty = self.workspace.successor();
        self.open_with(move || load(&path, empty), window, cx);
    }

    fn open_with(
        &mut self,
        load: impl FnOnce() -> Result<Opened, LoadError> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_executor().spawn(async move { load() });
        // Choosing something else meanwhile drops this task and its result.
        self.files.opening = Some(cx.spawn_in(window, async move |view, cx| {
            let opened = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.files.opening = None;
                match opened {
                    Ok(opened) => {
                        let before = view.files.file.clone();
                        let show: Then = Box::new(move |view, window, cx| {
                            // It has just been saved, so what was read is outdated.
                            if let Opened::Workspace(ready) = &opened
                                && let (None, Some(file)) = (&ready.recovered, &ready.file)
                                && let Some(now) = &view.files.file
                                && now.path == file.path
                                && view.files.file != before
                            {
                                let path = file.path.clone();
                                return view.open_path(path, window, cx);
                            }
                            view.show(opened, window, cx);
                        });
                        let leave = |view: &mut Self, window: &mut Window, cx: &mut Context<_>| {
                            view.leave(show, window, cx);
                        };
                        view.when_free(Box::new(leave), window, cx);
                    }
                    Err(error) => {
                        let why = format!("{error}.");
                        view.explain("The file could not be opened", &why, window, cx);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn show(&mut self, opened: Opened, window: &mut Window, cx: &mut Context<Self>) {
        let ready = match opened {
            Opened::Folder(path) => return self.open(path, cx),
            Opened::Workspace(ready) => *ready,
        };
        let (view, file) = (ready.view, ready.file.clone());
        let (recovered, remarks) = (ready.recovered.clone(), ready.remarks.clone());
        self.restore(ready, cx);
        match view {
            Look::Center(center, zoom) => self.canvas.look_at(center, zoom),
            Look::Corner(corner, zoom) => self.canvas.look_from(corner, zoom),
            Look::Start => {}
        }
        self.arrived(file);
        if let Some(copy) = &recovered {
            self.files.abandoned.retain(|other| other != copy);
            self.files.recovered = recovered;
            self.files.saved = None;
        }
        if !remarks.is_empty() {
            let why = format!("{} The original file stays as it is.", remarks.join(" "));
            self.explain("Some things look different here", &why, window, cx);
        }
    }

    pub fn save(&mut self, then: Option<Then>, window: &mut Window, cx: &mut Context<Self>) {
        match self.files.file {
            Some(_) => self.write(Target::Same, then, window, cx),
            None => self.save_as(then, window, cx),
        }
    }

    pub fn save_as(&mut self, then: Option<Then>, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.asking.is_some() || !self.can_save() {
            return;
        }
        self.release();
        // Beside the previous file, or where documents usually are, but not in the
        // folder that is being looked at.
        let beside = self.files.file.as_ref().and_then(|file| file.path.parent());
        let folder = beside.map(Path::to_path_buf).or_else(|| {
            let home = std::env::home_dir()?;
            Some(home.join("Documents"))
        });
        let suggested = format!("{}.{EXTENSION}", self.name.replace(['/', ':'], "-"));
        let folder = folder.unwrap_or_else(|| "/".into());
        let choice = cx.prompt_for_new_path(&folder, Some(&suggested));
        let asked = Instant::now();
        self.files.asking = Some(cx.spawn_in(window, async move |view, cx| {
            let choice = choice.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.files.asking = None;
                match choice {
                    Ok(Ok(Some(path))) => view.write(chosen(path), then, window, cx),
                    Ok(Err(error)) => {
                        view.notice = Some(format!("Could not show the file panel: {error}"));
                    }
                    Ok(Ok(None)) | Err(_) => view.explain_no_panel(asked),
                }
                view.answered(window, cx);
            });
        }));
    }

    /// There is something to save.
    pub fn can_save(&self) -> bool {
        self.workspace.root().is_some() || !self.workspace.catalog().is_empty()
    }

    fn write(
        &mut self,
        target: Target,
        then: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.release();
        if self.is_saving() {
            // It has to include what has changed since the one in progress began,
            // and to come before the window closes.
            let next = &mut self.files.next;
            let leaves = |next: &Next| matches!(next, Next::Leave(_));
            let place = next.iter().position(leaves).unwrap_or(next.len());
            next.insert(place, Next::Save(target, then));
            return;
        }
        let (path, replace) = match (target, &self.files.file) {
            (Target::Other(path, replace), _) => (path, replace),
            (Target::Same, Some(file)) => {
                let known = file.revision.map_or(Replace::Any, Replace::Known);
                (file.path.clone(), known)
            }
            (Target::Same, None) => return,
        };
        let state = self.workspace.state();
        let document = self
            .workspace
            .snapshot(self.workspace.looks_at(&self.canvas));
        let workspace = self.files.workspace;
        let to = path.clone();
        let work = cx.background_executor().spawn(async move {
            let saved = store::save(&document, &to, replace)?;
            // As `store::read` names it, so that the two can be compared.
            Ok((to.canonicalize().unwrap_or(to), saved))
        });
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = work.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if view.files.workspace == workspace {
                    view.files.saving = None;
                    match result {
                        Ok((path, saved)) => view.wrote(path, state, saved, then, window, cx),
                        Err(error) => view.failed(path, error, then, window, cx),
                    }
                    cx.notify();
                }
            });
        });
        self.files.saving = Some((state, task));
        cx.notify();
    }

    fn wrote(
        &mut self,
        path: PathBuf,
        state: State,
        saved: Saved,
        then: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.name = name_of(&path);
        self.files.file = Some(Origin {
            path,
            revision: saved.revision,
        });
        // Later changes still have to be saved.
        self.files.saved = Some(state);
        // Forces an update of the path that the window stands for.
        self.files.shown = Default::default();
        if self.is_edited() {
            // The next copy has to refer to the file as it is now.
            self.files.backed_up = None;
        } else if saved.doubt.is_none() {
            self.discard_copies();
        } else {
            // The copy stays until the window closes or the next save.
            self.files.backed_up = None;
        }
        self.notice = saved
            .doubt
            .map(|error| format!("Saved, but a power failure could still undo it: {error}"));
        if let Some(then) = then {
            self.files.next.push_back(Next::Leave(then));
        }
        self.go_on(window, cx);
    }

    /// Does what had to wait for a save.
    fn go_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        while self.files.saving.is_none()
            && let Some(next) = self.files.next.pop_front()
        {
            match next {
                Next::Save(target, then) => self.write(target, then, window, cx),
                Next::Leave(then) => {
                    let leave = |view: &mut Self, window: &mut Window, cx: &mut Context<_>| {
                        view.leave(then, window, cx);
                    };
                    self.when_free(Box::new(leave), window, cx);
                }
            }
        }
    }

    /// The previous file is as it was, and so are the unsaved changes.
    fn failed(
        &mut self,
        path: PathBuf,
        error: SaveError,
        then: Option<Then>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another file may still work. Everything else would fail again, or lose
        // the changes.
        let elsewhere = |next: &Next| matches!(next, Next::Save(Target::Other(..), _));
        self.files.next.retain(elsewhere);
        self.go_on(window, cx);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let (question, detail) = match &error {
            SaveError::Changed => (
                format!("“{name}” has been changed by another program"),
                "Replacing it discards those changes.".into(),
            ),
            SaveError::Exists => (
                format!("“{name}” exists already"),
                "Replacing it discards its contents.".into(),
            ),
            _ => (
                format!("“{name}” could not be saved"),
                format!("{error}. Your changes are still here."),
            ),
        };
        let can_replace = matches!(error, SaveError::Changed | SaveError::Exists);
        let answers: &[&str] = match can_replace {
            true => &["Save As…", "Cancel", "Replace"],
            false => &["Save As…", "Cancel"],
        };
        let answered = move |view: &mut Self,
                             answer: usize,
                             window: &mut Window,
                             cx: &mut Context<Self>| match answer {
            0 => view.save_as(then, window, cx),
            2 => view.write(Target::Other(path, Replace::Any), then, window, cx),
            _ => {}
        };
        self.ask(&question, &detail, answers, window, cx, answered);
    }

    /// The only selected object's file, if it could not be found.
    pub fn lost(&self) -> Option<AssetId> {
        let &[object] = self.canvas.selection().ids() else {
            return None;
        };
        let asset = self.asset(object)?;
        let absent = matches!(self.workspace.presence(asset), Some(Presence::Absent(_)));
        absent.then_some(asset)
    }

    /// Lets the user say where a missing file is now.
    pub fn locate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asset) = self.lost() else { return };
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Use This File".into()),
        };
        self.pick(options, window, cx, move |view, path, window, cx| {
            let Some(before) = view.workspace.catalog().get(asset) else {
                return; // Another workspace was opened meanwhile.
            };
            let (before, absent) = (before.locator.clone(), view.workspace.absent());
            let workspace = view.files.workspace;
            let root = view.workspace.root().map(|root| root.path.clone());
            let work = cx.background_executor().spawn(async move {
                let found = survey::look(&path)?;
                let moved = survey::moved_folder(before.as_path(), &path);
                let others = moved.map(|(from, to)| {
                    let absent = absent.into_iter().filter(|known| known.id != asset);
                    let files = survey::moved_files(&from, &to, absent.collect());
                    // Often only a part of it has moved.
                    let is_gone = |root: &PathBuf| {
                        let look = fs::symlink_metadata(root);
                        look.is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
                    };
                    Moved {
                        root: root.filter(is_gone),
                        from,
                        to,
                        files,
                    }
                });
                io::Result::Ok((found, others))
            });
            cx.spawn_in(window, async move |view, cx| {
                let result = work.await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.files.workspace != workspace {
                        return;
                    }
                    match result {
                        Ok((found, others)) => view.relink(asset, found, others, window, cx),
                        Err(error) => {
                            let why = format!("{error}.");
                            view.explain("The file could not be read", &why, window, cx);
                        }
                    }
                });
            })
            .detach();
        });
    }

    fn relink(
        &mut self,
        asset: AssetId,
        found: Observation,
        others: Option<Moved>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.workspace.relink(asset, found) {
            Ok(()) => self.recheck([asset]),
            Err(RelocateError::LocatorInUse(_)) => {
                let why = "Two different files cannot become one.";
                return self.explain("That file is on the canvas already", why, window, cx);
            }
            Err(RelocateError::UnknownAsset) => return,
        }
        cx.notify();
        let others = others.filter(|moved| !moved.files.is_empty());
        let Some(Moved {
            from,
            to,
            files,
            root,
        }) = others
        else {
            return;
        };
        let question = match files.len() {
            1 => "Another missing file is in the same place".into(),
            count => format!("{count} other missing files are in the same place"),
        };
        let detail = format!(
            "They were in {} and have the same names and sizes in {}.",
            from.display(),
            to.display()
        );
        let workspace = self.files.workspace;
        self.ask(
            &question,
            &detail,
            &["Use Them Too", "Only This One"],
            window,
            cx,
            move |view, answer, _, cx| {
                if answer != 0 || view.files.workspace != workspace {
                    return;
                }
                let mut relinked = Vec::new();
                for (asset, found) in files {
                    // Fails if the file has come to the canvas in another way.
                    if view.workspace.relink(asset, found).is_ok() {
                        relinked.push(asset);
                    }
                }
                view.recheck(relinked);
                if let Some(rest) = root.as_deref().and_then(|r| r.strip_prefix(&from).ok()) {
                    let root = if rest.as_os_str().is_empty() {
                        to
                    } else {
                        to.join(rest)
                    };
                    view.workspace.move_root(root);
                }
                cx.notify();
            },
        );
    }
}

/// Adds the extension if it is missing. The panel has asked before replacing
/// the name that was entered, but not another one.
fn chosen(path: PathBuf) -> Target {
    if path
        .extension()
        .is_some_and(|extension| extension == EXTENSION)
    {
        return Target::Other(path, Replace::Any);
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(EXTENSION);
    Target::Other(name.into(), Replace::Nothing)
}

fn ago(time: SystemTime) -> String {
    let minutes = time.elapsed().unwrap_or_default().as_secs() / 60;
    let plural = |count: u64, unit: &str| match count {
        1 => format!("1 {unit} ago"),
        _ => format!("{count} {unit}s ago"),
    };
    match minutes {
        0 => "just now".into(),
        1..60 => plural(minutes, "minute"),
        60..1440 => plural(minutes / 60, "hour"),
        _ => plural(minutes / 1440, "day"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        desktop::{Quit, key_bindings, quit},
        view::tests::{Fixture, center, drag, finish, open_view, settle, tiles},
    };
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use serde_json::json;
    use visual_manager_core::geometry::Rect;

    type View = Entity<WorkspaceView>;

    /// A window with the commands of the app that shows a folder or workspace.
    fn open(path: PathBuf, cx: &mut TestAppContext) -> (View, &mut VisualTestContext) {
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let (view, cx) = open_view(Some(path), cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        finish(&view, cx);
        settle(&view, cx);
        (view, cx)
    }

    /// Everything that has to survive being saved.
    fn arrangement(view: &View, cx: &mut VisualTestContext) -> Vec<(PathBuf, Rect)> {
        view.read_with(cx, |view, _| {
            let objects = view.workspace.scene().paint_order();
            let path = |id| view.locator(id).unwrap().as_path().to_path_buf();
            objects.map(|o| (path(o.id), o.bounds)).collect()
        })
    }

    fn move_object(view: &View, index: usize, by: (f32, f32), cx: &mut VisualTestContext) {
        let from = center(view, index, cx);
        drag(cx, MouseButton::Left, from, by);
        let to = from + gpui::point(gpui::px(by.0), gpui::px(by.1));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    }

    fn edited(view: &View, cx: &mut VisualTestContext) -> bool {
        view.read_with(cx, |view, _| view.is_edited())
    }

    fn save_to(path: &Path, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("secondary-s");
        let path = path.to_path_buf();
        cx.simulate_new_path_selection(|_| Some(path));
        cx.run_until_parked();
    }

    fn question(cx: &VisualTestContext) -> String {
        cx.pending_prompt().expect("a question").0
    }

    fn answer(answer: &str, cx: &mut VisualTestContext) {
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_saved_workspace_opens_exactly_as_it_was(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(5), Fixture::new(0));
        media.image("a.png");
        let file = elsewhere.0.join("My work.vmanager");
        let (before, look) = {
            let (view, cx) = open(media.0.clone(), cx);
            assert!(!edited(&view, cx), "finding files is not an edit");
            move_object(&view, 1, (230., 90.), cx);
            assert!(edited(&view, cx));
            cx.simulate_keystrokes("secondary-=");
            save_to(&file, cx);
            assert!(!edited(&view, cx));
            assert_eq!(cx.window_title().as_deref(), Some("My work"));
            (
                arrangement(&view, cx),
                view.read_with(cx, |view, _| view.canvas.looks_at()),
            )
        };
        assert_eq!(before.last().unwrap().0, media.0.join("00001"), "raised");

        // Found in another order than before, and with a new file.
        fs::write(media.0.join("00000-new"), "").unwrap();
        let (view, cx) = open(file, cx);
        assert!(!edited(&view, cx));
        let after = arrangement(&view, cx);
        assert_eq!(after.len(), before.len() + 1);
        let kept: Vec<_> = after
            .iter()
            .filter(|(path, _)| !path.ends_with("00000-new"))
            .cloned()
            .collect();
        assert_eq!(kept, before);
        assert_eq!(view.read_with(cx, |view, _| view.canvas.looks_at()), look);
        let status = view.read_with(cx, |view, _| view.workspace.absences());
        assert!(status.is_empty());
    }

    #[gpui::test]
    fn a_file_that_comes_back_is_shown_when_looking_again(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(0), Fixture::new(0));
        media.image("a.png");
        let file = elsewhere.0.join("a.vmanager");
        {
            let (_, cx) = open(media.0.clone(), cx);
            save_to(&file, cx);
        }
        let (at, away) = (media.0.join("a.png"), elsewhere.0.join("a.png"));
        fs::rename(&at, &away).unwrap();
        let (view, cx) = open(file, cx);
        let remark = |view: &View, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                view.remark(view.workspace.scene().objects()[0].id)
            })
        };
        assert_eq!(remark(&view, cx), Some("missing"));

        fs::rename(away, at).unwrap();
        cx.simulate_keystrokes("secondary-r");
        finish(&view, cx);
        settle(&view, cx);
        assert_eq!(remark(&view, cx), None);
    }

    #[gpui::test]
    fn changes_during_a_save_still_have_to_be_saved(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        move_object(&view, 0, (300., 0.), cx);
        save_to(&file, cx);
        let first = fs::read(&file).unwrap();

        // Both saves and the change come before the first one has finished.
        view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx);
            assert!(view.is_saving());
            view.canvas.select_all(view.workspace.scene());
            view.workspace.duplicate(&mut view.canvas);
        });
        cx.run_until_parked();
        assert!(edited(&view, cx), "the copies are not in the file");

        view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx);
            view.workspace.duplicate(&mut view.canvas);
            view.save(None, window, cx);
        });
        cx.run_until_parked();
        assert!(!edited(&view, cx), "the second save has everything");
        assert!(fs::read(&file).unwrap().len() > first.len());
        let count = tiles(&view, cx);
        assert_eq!(count, 9, "three files with two copies each");
        let (view, cx) = open(file, cx);
        assert_eq!(tiles(&view, cx), count);
    }

    #[gpui::test]
    fn undo_restores_the_saved_state_and_gestures_are_single_steps(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(4), Fixture::new(0));
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&elsewhere.0.join("a.vmanager"), cx);
        let start = arrangement(&view, cx);
        move_object(&view, 0, (300., 200.), cx);
        let moved = arrangement(&view, cx);
        assert_ne!(moved, start);
        cx.simulate_keystrokes("secondary-z");
        assert_eq!(arrangement(&view, cx), start);
        assert!(!edited(&view, cx), "back to what was saved");
        cx.simulate_keystrokes("secondary-shift-z");
        assert_eq!(arrangement(&view, cx), moved);
        cx.simulate_keystrokes("secondary-z");

        // Escape leaves nothing to undo.
        let from = center(&view, 0, cx);
        drag(cx, MouseButton::Left, from, (100., 0.));
        cx.simulate_keystrokes("escape");
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::default());
        assert!(!edited(&view, cx));

        cx.simulate_keystrokes("secondary-a secondary-d");
        assert_eq!(tiles(&view, cx), 8);
        cx.simulate_keystrokes("backspace");
        assert_eq!(tiles(&view, cx), 4);
        cx.simulate_keystrokes("secondary-z secondary-z");
        assert_eq!(arrangement(&view, cx), start);
        assert!(!edited(&view, cx));
        let files = fs::read_dir(&media.0).unwrap().count();
        assert_eq!(files, 4, "removing an object leaves its file");
    }

    #[gpui::test]
    fn closing_asks_about_unsaved_work(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        move_object(&view, 0, (300., 0.), cx);
        let weak = view.downgrade();

        cx.simulate_keystrokes("secondary-w");
        assert!(question(cx).starts_with("Save the changes"));
        answer("Cancel", cx);
        assert!(edited(&view, cx), "still open");

        // Cancelling the panel cancels closing as well.
        cx.simulate_keystrokes("secondary-w");
        answer("Save", cx);
        cx.simulate_new_path_selection(|_| None);
        cx.run_until_parked();
        assert!(edited(&view, cx));

        cx.simulate_keystrokes("secondary-w");
        answer("Save", cx);
        let to = file.clone();
        cx.simulate_new_path_selection(|_| Some(to));
        cx.run_until_parked();
        assert!(file.exists());
        drop(view);
        cx.run_until_parked();
        assert!(weak.upgrade().is_none(), "closed after saving");
    }

    /// While the window is minimized, macOS sends the command to the app.
    #[gpui::test]
    fn quitting_asks_about_unsaved_work_even_without_an_active_window(cx: &mut TestAppContext) {
        let media = Fixture::new(3);
        let (view, cx) = open(media.0.clone(), cx);
        cx.cx.update(|cx| {
            cx.on_action(|_: &Quit, cx| quit(cx));
        });
        move_object(&view, 0, (300., 0.), cx);
        cx.deactivate_window();
        for _ in 0..2 {
            cx.cx.update(|cx| cx.dispatch_action(&Quit));
            cx.run_until_parked();
            assert!(question(cx).starts_with("Save the changes"));
        }
        answer("Cancel", cx);
        assert!(edited(&view, cx), "still open");
    }

    #[gpui::test]
    fn another_workspace_comes_only_after_the_question(cx: &mut TestAppContext) {
        let (media, other) = (Fixture::new(3), Fixture::new(7));
        let (view, cx) = open(media.0.clone(), cx);
        move_object(&view, 0, (300., 0.), cx);
        let folder = other.0.clone();
        cx.simulate_keystrokes("secondary-o");
        cx.simulate_path_prompt_response(|_| Some(vec![folder]));
        cx.run_until_parked();
        assert_eq!(tiles(&view, cx), 3, "not yet");
        answer("Don’t Save", cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 7);
        assert!(!edited(&view, cx));

        cx.simulate_keystrokes("secondary-n");
        assert!(!cx.has_pending_prompt(), "nothing to lose");
        assert_eq!(tiles(&view, cx), 0);
    }

    #[gpui::test]
    fn a_file_that_cannot_be_opened_changes_nothing(cx: &mut TestAppContext) {
        let media = Fixture::new(3);
        let (view, cx) = open(media.0.clone(), cx);
        for (name, contents) in [
            (
                "a.vmanager",
                "{\"format\":\"visual-manager-workspace\",\"version\":99}",
            ),
            (
                "b.vmanager",
                "{\"format\":\"visual-manager-workspace\",\"vers",
            ),
            ("c.jpg", "a photo"),
        ] {
            let other = Fixture::new(0);
            let path = other.0.join(name);
            fs::write(&path, contents).unwrap();
            view.update_in(cx, |view, window, cx| {
                view.open_path(path.clone(), window, cx);
            });
            cx.run_until_parked();
            assert_eq!(question(cx), "The file could not be opened", "{name}");
            answer("OK", cx);
            assert_eq!(tiles(&view, cx), 3);
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
        }
    }

    #[gpui::test]
    fn saving_never_overwrites_what_another_program_wrote(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        let mut theirs = fs::read(&file).unwrap();
        theirs.push(b'\n');
        fs::write(&file, &theirs).unwrap();

        move_object(&view, 0, (300., 0.), cx);
        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        assert!(question(cx).contains("changed by another program"));
        answer("Cancel", cx);
        assert_eq!(fs::read(&file).unwrap(), theirs);
        assert!(edited(&view, cx));

        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        answer("Replace", cx);
        assert_ne!(fs::read(&file).unwrap(), theirs);
        assert!(!edited(&view, cx));

        // A name without the extension may stand for a file that exists.
        move_object(&view, 1, (0., 300.), cx);
        let ours = fs::read(&file).unwrap();
        cx.simulate_keystrokes("secondary-shift-s");
        let bare = elsewhere.0.join("a");
        cx.simulate_new_path_selection(|_| Some(bare));
        cx.run_until_parked();
        assert!(question(cx).contains("exists already"));
        answer("Cancel", cx);
        assert_eq!(fs::read(&file).unwrap(), ours);

        // Media is never replaced, even if the user agrees to it in the panel.
        let photo = elsewhere.0.join("photo.vmanager");
        fs::write(&photo, "pixels").unwrap();
        cx.simulate_keystrokes("secondary-shift-s");
        let chosen = photo.clone();
        cx.simulate_new_path_selection(|_| Some(chosen));
        cx.run_until_parked();
        assert!(question(cx).contains("could not be saved"));
        answer("Cancel", cx);
        assert_eq!(fs::read(&photo).unwrap(), b"pixels");
        assert!(edited(&view, cx));
    }

    #[gpui::test]
    fn work_survives_a_crash_until_it_is_saved(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let folder = elsewhere.0.join("Recovery");
        let copies = || {
            let entries = fs::read_dir(&folder).unwrap().flatten();
            let copies = entries.filter(|e| e.path().extension() == Some(EXTENSION.as_ref()));
            copies.count()
        };
        let recover = |view: &View, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.recover_from(folder.clone(), false, window, cx);
            });
            cx.run_until_parked();
        };
        let before = {
            let (view, cx) = open(media.0.clone(), cx);
            recover(&view, cx);
            assert!(!cx.has_pending_prompt(), "nothing to recover");
            cx.executor().advance_clock(BACKUP_DELAY * 3);
            cx.run_until_parked();
            move_object(&view, 0, (300., 200.), cx);
            let before = arrangement(&view, cx);
            cx.executor().advance_clock(BACKUP_DELAY);
            cx.run_until_parked();
            // The app ends without a chance to do anything. What was ordered may
            // still be written.
            view.update(cx, |view, _| view.files.keeper = None);
            before
        };
        assert_eq!(copies(), 1);

        let (view, cx) = open_view(None, cx);
        recover(&view, cx);
        assert!(question(cx).starts_with("Recover"));
        answer("Recover", cx);
        finish(&view, cx);
        assert_eq!(arrangement(&view, cx), before);
        assert!(edited(&view, cx), "it has never been saved");
        assert_eq!(copies(), 1, "kept until it is saved");
        let file = elsewhere.0.join("a.vmanager");
        view.update_in(cx, |view, window, cx| view.save(None, window, cx));
        let to = file.clone();
        cx.simulate_new_path_selection(|_| Some(to));
        cx.run_until_parked();
        assert!(!edited(&view, cx));
        view.update(cx, |view, _| view.files.keeper = None);
        assert_eq!(copies(), 0);
        assert!(file.exists());
    }

    #[gpui::test]
    fn quitting_without_a_question_keeps_a_copy(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let folder = elsewhere.0.join("Recovery");
        let (view, cx) = open(media.0.clone(), cx);
        view.update_in(cx, |view, window, cx| {
            view.recover_from(folder.clone(), false, window, cx);
        });
        cx.run_until_parked();
        move_object(&view, 0, (300., 200.), cx);
        let before = arrangement(&view, cx);
        cx.cx.update(|cx| cx.shutdown()); // As when macOS logs out.
        let left = Recovery::open(folder).unwrap().abandoned();
        let (document, origin) = recovery::read(&left[0]).unwrap();
        assert_eq!(document.objects.len(), before.len());
        assert_eq!(document.objects.last().unwrap().bounds, before[2].1);
        assert!(origin.is_none());
    }

    #[gpui::test]
    fn missing_files_keep_their_place_and_can_be_located(cx: &mut TestAppContext) {
        let elsewhere = Fixture::new(0);
        let old = elsewhere.0.join("old");
        fs::create_dir(&old).unwrap();
        for index in 0..4 {
            fs::write(old.join(format!("{index}.txt")), "x".repeat(index)).unwrap();
        }
        let file = elsewhere.0.join("a.vmanager");
        let before = {
            let (view, cx) = open(old.clone(), cx);
            move_object(&view, 2, (300., 200.), cx);
            save_to(&file, cx);
            arrangement(&view, cx)
        };
        // Two files go to another folder, where one has changed since.
        let new = elsewhere.0.join("new");
        fs::create_dir(&new).unwrap();
        for name in ["1.txt", "2.txt", "3.txt"] {
            fs::rename(old.join(name), new.join(name)).unwrap();
        }
        fs::write(new.join("3.txt"), "something else").unwrap();

        let (view, cx) = open(file, cx);
        assert_eq!(arrangement(&view, cx), before, "nothing is dropped");
        view.update(cx, |view, cx| {
            let missing = visual_manager_core::survey::Absence::Missing;
            assert_eq!(view.workspace.absences()[&missing], 3);
            let objects = view.workspace.scene().objects();
            let first = objects
                .iter()
                .find(|o| view.locator(o.id).unwrap().as_path().ends_with("1.txt"));
            let first = first.unwrap().id;
            assert_eq!(view.remark(first), Some("missing"));
            view.canvas.select([first].into_iter().collect());
            assert!(view.lost().is_some());
            cx.notify();
        });
        view.update_in(cx, |view, window, cx| view.locate(window, cx));
        let found = new.join("1.txt");
        cx.simulate_path_prompt_response(|_| Some(vec![found]));
        cx.run_until_parked();
        assert_eq!(question(cx), "Another missing file is in the same place");
        answer("Use Them Too", cx);
        let after = arrangement(&view, cx);
        let bounds = |list: &[(PathBuf, Rect)]| list.iter().map(|x| x.1).collect::<Vec<_>>();
        assert_eq!(bounds(&after), bounds(&before));
        let in_new = after.iter().filter(|(path, _)| path.starts_with(&new));
        assert_eq!(
            in_new.count(),
            2,
            "the changed file is not taken for the old"
        );
        assert!(edited(&view, cx));
    }

    #[gpui::test]
    fn a_canvas_of_the_old_app_is_only_read(cx: &mut TestAppContext) {
        let (project, elsewhere) = (Fixture::new(0), Fixture::new(0));
        project.image("a.png");
        let item = |id: &str, kind: &str, path: &str, x: f64| {
            json!({"id": id, "type": kind, "filePath": path, "x": x, "y": 40.0,
                   "width": 160.0, "height": 90.0})
        };
        let mut items = vec![
            item("1", "image", "a.png", 20.),
            item("2", "video", "b.mp4", 90.),
        ];
        items[0]["crop"] = json!({"top": 10, "right": 0, "bottom": 0, "left": 0});
        let canvas = json!({"items": items, "viewport": {"x": 30, "y": 10, "zoom": 2}});
        let original = serde_json::to_vec_pretty(&canvas).unwrap();
        let old = project.0.join("canvas.json");
        fs::write(&old, &original).unwrap();

        let (view, cx) = open(old.clone(), cx);
        let detail = cx.pending_prompt().unwrap().1;
        assert!(detail.contains("1 cropped item"), "{detail}");
        assert!(detail.contains("1 video"), "{detail}");
        answer("OK", cx);
        settle(&view, cx);
        view.read_with(cx, |view, _| {
            let bounds: Vec<_> = view
                .workspace
                .scene()
                .paint_order()
                .map(|o| o.bounds)
                .collect();
            assert_eq!(bounds[0], Rect::new(20., 30., 160., 100.));
            assert_eq!(bounds[1], Rect::new(90., 40., 160., 90.));
            let screen = view.canvas.camera().project(bounds[0]);
            assert_eq!(screen, Rect::new(100., 80., 320., 200.));
        });
        assert_eq!(tiles(&view, cx), 2, "the rest of the folder stays out");

        let saved = elsewhere.0.join("new.vmanager");
        save_to(&saved, cx);
        assert!(saved.exists());
        assert_eq!(fs::read(&old).unwrap(), original);
    }

    // Found by an independent review. Each failed before its fix.

    /// Save As while the previous save is still being written.
    #[gpui::test]
    fn save_as_goes_to_the_chosen_file_even_during_a_save(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let (a, b) = (
            elsewhere.0.join("a.vmanager"),
            elsewhere.0.join("b.vmanager"),
        );
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&a, cx);
        move_object(&view, 0, (300., 0.), cx);
        cx.simulate_keystrokes("secondary-shift-s"); // The panel is on screen and not modal.
        let to = b.clone();
        view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx); // Command S, on a slow disk.
            view.canvas.select_all(view.workspace.scene());
            view.workspace.duplicate(&mut view.canvas); // Only meant for b.
            // What the panel's task does with the answer.
            view.files.asking = None;
            view.write(chosen(to), None, window, cx);
        });
        cx.run_until_parked();
        let count = |path: &Path| {
            let document = store::open(&store::read(path).unwrap()).unwrap();
            document.objects.len()
        };
        assert!(
            b.exists(),
            "b was never written; a has {} objects",
            count(&a)
        );
        assert_eq!(count(&a), 3);
    }

    /// The same through the real panel, over many schedules.
    #[gpui::test(iterations = 40)]
    fn save_as_through_the_panel_during_a_save(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(2), Fixture::new(0));
        let (a, b) = (
            elsewhere.0.join("a.vmanager"),
            elsewhere.0.join("b.vmanager"),
        );
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&a, cx);
        move_object(&view, 0, (300., 0.), cx);
        cx.simulate_keystrokes("secondary-shift-s");
        view.update_in(cx, |view, window, cx| view.save(None, window, cx));
        let to = b.clone();
        cx.simulate_new_path_selection(|_| Some(to));
        cx.run_until_parked();
        assert!(b.exists(), "the chosen file was never written");
    }

    /// Only a subfolder has moved; the folder of the workspace is still there.
    #[gpui::test]
    fn locating_a_moved_subfolder_keeps_the_folder_of_the_workspace(cx: &mut TestAppContext) {
        let place = Fixture::new(0);
        let media = place.0.join("media");
        let archive = place.0.join("archive");
        for (name, text) in [
            ("keep.txt", "keep"),
            ("sub/1.txt", "1"),
            ("sub/2.txt", "22"),
        ] {
            let path = media.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::create_dir(&archive).unwrap();
        fs::write(archive.join("unrelated.txt"), "not in the workspace").unwrap();
        let file = place.0.join("a.vmanager");
        {
            let (_view, cx) = open(media.clone(), cx);
            save_to(&file, cx);
        }
        fs::rename(media.join("sub"), archive.join("sub")).unwrap();
        let (view, cx) = open(file.clone(), cx);
        view.update(cx, |view, cx| {
            let objects = view.workspace.scene().objects();
            let first = objects
                .iter()
                .find(|o| view.locator(o.id).unwrap().as_path().ends_with("1.txt"));
            let first = first.unwrap().id;
            view.canvas.select([first].into_iter().collect());
            cx.notify();
        });
        view.update_in(cx, |view, window, cx| view.locate(window, cx));
        let found = archive.join("sub/1.txt");
        cx.simulate_path_prompt_response(|_| Some(vec![found]));
        cx.run_until_parked();
        answer("Use Them Too", cx);
        let root = view.read_with(cx, |view, _| view.workspace.root().unwrap().path.clone());
        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        let (view, cx) = open(file, cx);
        let shown: Vec<_> = arrangement(&view, cx)
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        assert!(
            !shown.contains(&archive.join("unrelated.txt")),
            "root {root:?}, shows {shown:?}"
        );
        assert_eq!(root, media);
    }

    /// Opening the file that is being edited, and saving when asked.
    #[gpui::test]
    fn opening_the_same_file_shows_what_was_just_saved(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        move_object(&view, 0, (300., 0.), cx);
        let moved = arrangement(&view, cx);
        let again = file.clone();
        view.update_in(cx, |view, window, cx| view.open_path(again, window, cx));
        cx.run_until_parked();
        answer("Save", cx);
        finish(&view, cx);
        let shown = arrangement(&view, cx);
        // The consequence: the next save claims that another program interfered.
        move_object(&view, 1, (0., 300.), cx);
        cx.simulate_keystrokes("secondary-s");
        cx.run_until_parked();
        let asked = cx.pending_prompt();
        assert_eq!(shown, moved, "stale contents; the next save asks {asked:?}");
    }

    /// Undo back to the last saved state while a newer state is being written.
    #[gpui::test]
    fn undoing_during_a_save_is_an_unsaved_change(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        let start = arrangement(&view, cx);
        move_object(&view, 0, (300., 0.), cx);
        let left = view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx);
            view.workspace.undo(&mut view.canvas);
            let left = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = left.clone();
            // What closing the window does, without closing it.
            view.leave(Box::new(move |_, _, _| flag.set(true)), window, cx);
            left.get()
        });
        cx.run_until_parked();
        let saved = store::open(&store::read(&file).unwrap()).unwrap();
        let shown = start.iter().map(|x| x.1).collect::<Vec<_>>();
        let on_disk = saved.objects.iter().map(|o| o.bounds).collect::<Vec<_>>();
        assert!(
            !left || shown == on_disk,
            "closed without a question; the file has the undone move"
        );
    }

    /// A save fails while the question about closing is on screen.
    #[gpui::test]
    fn a_failed_save_does_not_take_over_a_question_on_screen(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        fs::write(&file, "changed by another program").unwrap();
        move_object(&view, 0, (300., 0.), cx);
        view.update_in(cx, |view, window, cx| {
            view.leave(Box::new(|_, _, _| {}), window, cx);
            view.save(None, window, cx); // Command S does not ask what is on screen.
        });
        cx.run_until_parked();
        assert!(question(cx).starts_with("Save the changes"));
        let asking = |view: &View, cx: &mut VisualTestContext| {
            view.read_with(cx, |v, _| v.files.asking.is_some())
        };
        assert!(asking(&view, cx));
        answer("Don’t Save", cx);
        assert!(!edited(&view, cx), "the answer had no effect");
        assert!(
            question(cx).contains("changed by another program"),
            "it only waited"
        );
    }

    /// The folder comes from the command line as it was typed.
    #[gpui::test]
    fn a_relative_folder_can_be_saved_and_opened(cx: &mut TestAppContext) {
        let elsewhere = Fixture::new(0);
        let file = elsewhere.0.join("a.vmanager");
        {
            let (view, cx) = open("src".into(), cx);
            move_object(&view, 0, (300., 0.), cx);
            save_to(&file, cx);
            assert!(!edited(&view, cx), "the app says that it is saved");
        }
        let (view, cx) = open(file, cx);
        assert!(tiles(&view, cx) > 0, "{:?}", cx.pending_prompt());
    }

    /// Command S, another change, close, "Don't Save": the first save was asked for.
    #[gpui::test(iterations = 40)]
    fn dont_save_does_not_cancel_an_earlier_save(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        let before = fs::read(&file).unwrap();
        move_object(&view, 0, (300., 0.), cx);
        view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx);
            view.canvas.select_all(view.workspace.scene());
            view.workspace.duplicate(&mut view.canvas);
            view.leave(Box::new(|view, _, cx| view.empty(cx)), window, cx);
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer("Don’t Save");
        cx.run_until_parked();
        assert_ne!(
            fs::read(&file).unwrap(),
            before,
            "what Command S was pressed for is lost"
        );
    }

    /// A second Command S must not cancel closing.
    #[gpui::test]
    fn saving_twice_does_not_cancel_closing(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let file = elsewhere.0.join("a.vmanager");
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&file, cx);
        move_object(&view, 0, (300., 0.), cx);
        let left = std::rc::Rc::new(std::cell::Cell::new(false));
        let flag = left.clone();
        view.update_in(cx, |view, window, cx| {
            view.save(None, window, cx);
            view.leave(Box::new(move |_, _, _| flag.set(true)), window, cx);
            view.save(None, window, cx);
        });
        cx.run_until_parked();
        assert!(
            left.get() || cx.has_pending_prompt(),
            "neither closed nor asked"
        );
    }

    /// Opened work that arrives while a panel is open is not dropped silently.
    #[gpui::test]
    fn a_recovered_copy_that_could_not_be_shown_is_offered_again(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let folder = elsewhere.0.join("Recovery");
        let mut earlier = Recovery::open(folder.clone()).unwrap();
        earlier.write(Document::new(), None).unwrap();
        drop(earlier);
        let (view, cx) = open(media.0.clone(), cx);
        move_object(&view, 0, (300., 0.), cx);
        view.update_in(cx, |view, window, cx| {
            view.recover_from(folder.clone(), false, window, cx)
        });
        cx.run_until_parked();
        answer("Recover", cx);
        answer("Cancel", cx); // Of "Save the changes?"
        let offered = view.read_with(cx, |view, _| view.can_recover());
        assert!(
            offered,
            "the menu item is gone although the copy is still there"
        );
    }

    /// Whoever only starts the app from the Finder is never asked.
    #[gpui::test]
    fn work_that_was_not_offered_is_a_click_away(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let folder = elsewhere.0.join("Recovery");
        let mut earlier = Recovery::open(folder.clone()).unwrap();
        earlier.write(Document::new(), None).unwrap();
        drop(earlier);
        let (view, cx) = open(media.0.clone(), cx);
        view.update_in(cx, |view, window, cx| {
            view.recover_from(folder.clone(), true, window, cx)
        });
        cx.run_until_parked();
        assert!(
            !cx.has_pending_prompt(),
            "it was started for something else"
        );
        let button = cx.debug_bounds("RECOVER").expect("a button");
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        answer("Delete", cx);
        assert!(cx.debug_bounds("RECOVER").is_none());
    }

    /// The disk is full once; the work must be copied as soon as it is possible.
    #[gpui::test]
    fn a_failed_copy_is_tried_again(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let folder = elsewhere.0.join("Recovery");
        let (view, cx) = open(media.0.clone(), cx);
        view.update_in(cx, |view, window, cx| {
            view.recover_from(folder.clone(), false, window, cx)
        });
        cx.run_until_parked();
        use std::os::unix::fs::PermissionsExt;
        let mode = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o500);
        move_object(&view, 0, (300., 0.), cx);
        cx.executor().advance_clock(BACKUP_DELAY);
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(300)); // The thread fails.
        mode(0o700);
        for _ in 0..20 {
            cx.executor().advance_clock(BACKUP_DELAY);
            cx.run_until_parked();
        }
        std::thread::sleep(Duration::from_millis(500));
        let copies = fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension() == Some(EXTENSION.as_ref()))
            .count();
        assert_eq!(
            copies, 1,
            "100 seconds later there is still no copy, and no notice"
        );
    }

    /// A disk that never answers must not keep the window open for good.
    #[gpui::test]
    fn closing_need_not_wait_for_a_save(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let (view, cx) = open(media.0.clone(), cx);
        save_to(&elsewhere.0.join("a.vmanager"), cx);
        let left = std::rc::Rc::new(std::cell::Cell::new(0));
        view.update_in(cx, |view, window, cx| {
            // A save that hangs.
            let state = view.workspace.state();
            view.files.saving = Some((state, cx.spawn(async |_, _| std::future::pending().await)));
            for _ in 0..2 {
                let left = left.clone();
                view.leave(
                    Box::new(move |_, _, _| left.set(left.get() + 1)),
                    window,
                    cx,
                );
            }
        });
        cx.run_until_parked();
        assert_eq!(left.get(), 0);
        answer("Don’t Wait", cx);
        assert_eq!(left.get(), 1);
    }
}
