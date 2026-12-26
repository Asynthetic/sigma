//! The panel that tells what is known about the selected file.
//!
//! Reading a file can take long, or forever on a volume that does not answer. So
//! it happens on other threads, never more than [`MOST_READS`] at a time, and only
//! what belongs to the present selection is ever shown.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gpui::{Context, IntoElement, SharedString, Window, div, prelude::*, px};
use visual_manager_core::{
    details::{Details, Line, bytes, describe_turn},
    identity::{AssetId, Fingerprint},
    scene::ObjectId,
    survey::Absence,
    workspace::Presence,
};

use crate::{
    pictures::{self, MediaError},
    theme::Theme,
    view::WorkspaceView,
};

/// The second one lets the user go on when the first one hangs.
const MOST_READS: usize = 2;
const WIDTH: f32 = 264.0;

#[derive(Debug, Default, PartialEq)]
enum State {
    #[default]
    Reading,
    Known(Box<Details>),
    Failed(MediaError),
}

/// A read that was begun, with what its thread has to know.
pub struct Read {
    ticket: u64,
    path: PathBuf,
    cancelled: Arc<AtomicBool>,
}

/// A read that has not returned. If it hangs, being cancelled does not end it.
struct Running {
    ticket: u64,
    path: PathBuf,
    cancelled: Arc<AtomicBool>,
}

/// Follows the selection while the panel is open. It outlives the panel, so that
/// opening it again and again does not add reads to those that hang.
#[derive(Default)]
pub struct Inspector {
    pub is_open: bool,
    /// The selected file.
    file: Option<(AssetId, PathBuf)>,
    state: State,
    /// The revision that the previews last had. Only another one is a reason to
    /// read again, because what was read here may be newer.
    seen: Option<Fingerprint>,
    /// Something has to be read as soon as there is a thread for it.
    needed: bool,
    running: Vec<Running>,
    /// Of the latest read. The results of all others are ignored.
    ticket: u64,
}

impl Inspector {
    /// States what is selected, and the revision of its file if that is known.
    /// Returns a read that has to begin now, if any.
    pub fn follow(
        &mut self,
        file: Option<(AssetId, &Path)>,
        seen: Option<Fingerprint>,
    ) -> Option<Read> {
        let before = self.file.as_ref().map(|(asset, path)| (*asset, &**path));
        if before != file {
            self.cancel();
            self.file = file.map(|(asset, path)| (asset, path.to_owned()));
            self.state = State::Reading;
            self.seen = seen;
            self.needed = file.is_some();
        } else if file.is_some()
            && self.state != State::Reading
            && seen.is_some()
            && seen != self.seen
        {
            self.seen = seen;
            // What is known stays until the other revision is.
            self.needed |=
                !matches!(&self.state, State::Known(details) if Some(details.fingerprint) == seen);
        }
        let (_, path) = file.filter(|_| self.needed)?;
        // A file that does not answer must not take the place of all others.
        let is_read = self.running.iter().any(|read| read.path == path);
        if is_read || self.running.len() >= MOST_READS {
            return None;
        }
        self.needed = false;
        self.ticket += 1;
        let cancelled = Arc::new(AtomicBool::new(false));
        self.running.push(Running {
            ticket: self.ticket,
            path: path.to_owned(),
            cancelled: cancelled.clone(),
        });
        Some(Read {
            ticket: self.ticket,
            path: path.to_owned(),
            cancelled,
        })
    }

    /// Takes the result of a read. Returns whether that may change the panel or let
    /// another read begin.
    pub fn finish(&mut self, ticket: u64, result: Result<Details, MediaError>) -> bool {
        let Some(index) = self.running.iter().position(|read| read.ticket == ticket) else {
            return false;
        };
        let Running { cancelled, .. } = self.running.swap_remove(index);
        if ticket == self.ticket && !cancelled.load(Ordering::Relaxed) {
            self.state = match result {
                Ok(details) => State::Known(Box::new(details)),
                Err(error) => State::Failed(error),
            };
        }
        true
    }

    /// Forgets the selection, because the workspace is another one now.
    pub fn reset(&mut self) {
        self.cancel();
        self.file = None;
        self.state = State::Reading;
        self.needed = false;
    }

    /// Reads the file again, which may have changed or come back.
    pub fn recheck(&mut self) {
        self.needed = self.file.is_some();
    }

    fn cancel(&mut self) {
        for read in &self.running {
            read.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for Inspector {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Why there is nothing to tell about the contents of a file.
fn explain(error: MediaError, path: &Path) -> &'static str {
    match error {
        MediaError::Unavailable(_) => "The file cannot be read at the moment.",
        MediaError::ChangedWhileReading => "The file is being written.",
        MediaError::Unsupported if pictures::is_raw(path) => {
            "This RAW file has no embedded preview that can be shown, and RAW images are \
             not developed."
        }
        MediaError::Unsupported => "No picture can be shown for this kind of file.",
        MediaError::Corrupt => "The file is damaged or not complete.",
        MediaError::TooLarge => "The picture is too large to be shown.",
        MediaError::Cancelled => "",
    }
}

impl WorkspaceView {
    pub fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector.is_open ^= true;
        self.inspector.reset();
        cx.notify();
    }

    /// The object that the panel is about.
    fn inspected(&self) -> Option<ObjectId> {
        match self.canvas.selection().ids() {
            &[object] => Some(object),
            _ => None,
        }
    }

    /// Reads the selected file if the panel is open and does not know it yet.
    pub fn inspect(&mut self, cx: &mut Context<Self>) {
        if !self.inspector.is_open {
            return;
        }
        let shown = self.inspected().and_then(|object| self.shown(object));
        let is_there = |asset| !matches!(self.workspace.presence(asset), Some(Presence::Absent(_)));
        let shown = shown.filter(|shown| is_there(shown.asset));
        let seen = shown.and_then(|shown| Some(self.previews.source(shown)?.fingerprint));
        let file = shown.and_then(|shown| {
            let locator = &self.workspace.catalog().get(shown.asset)?.locator;
            Some((shown.asset, locator.as_path()))
        });
        let Some(read) = self.inspector.follow(file, seen) else {
            return;
        };
        let work = cx
            .background_executor()
            .spawn(async move { (read.ticket, pictures::details(&read.path, &read.cancelled)) });
        cx.spawn(async move |view, cx| {
            let (ticket, result) = work.await;
            // Without a view there is nobody to show it to.
            let _ = view.update(cx, |view, cx| {
                if view.inspector.finish(ticket, result) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Everything that the panel says, with nothing for what the file leaves out.
    fn inspection(&self, scale: f64) -> Option<(String, Vec<Line>, Option<&'static str>)> {
        let inspector = &self.inspector;
        let object = self.inspected()?;
        let (shown, locator) = (self.shown(object)?, self.locator(object)?);
        let name = locator.display_name().into_owned();
        let line = |label, value| Line { label, value };
        let is_current = inspector.file.as_ref().map(|it| it.0) == Some(shown.asset);
        let (mut lines, mut remark) = (Vec::new(), None);
        let known = match &inspector.state {
            _ if let Some(Presence::Absent(absence)) = self.workspace.presence(shown.asset) => {
                remark = Some(match absence {
                    Absence::Missing => "The file is missing.",
                    Absence::Disconnected => "The disk of this file is not connected.",
                    Absence::Denied => "There is no permission to read this file.",
                    Absence::Unknown => "The file cannot be read at the moment.",
                });
                None
            }
            State::Known(details) if is_current => Some(details),
            State::Failed(error) if is_current => {
                remark = Some(explain(*error, locator.as_path()));
                None
            }
            _ => {
                remark = Some("Reading…");
                None
            }
        };
        lines.extend(known.iter().flat_map(|details| details.lines()));
        let size = known.map(|details| details.fingerprint.size);
        let size = size.or(self.workspace.revision(shown.asset).map(|r| r.size));
        lines.insert(lines.len().min(1), line("File size", size.map(bytes)));
        // What the canvas has of it at the moment.
        let loaded = self.previews.tiers(shown).0.last().copied();
        if let Some((side, (width, height))) = loaded.zip(self.pixels(object)) {
            let part = (f64::from(side) / f64::from(width.max(height))).min(1.0);
            let side = |full: u32| (f64::from(full) * part).round().max(1.0);
            let loaded = format!("{} × {}", side(width), side(height));
            lines.push(line("Loaded preview", Some(loaded)));
        }
        let bounds = self.workspace.scene().get(object)?.bounds;
        if let Some((width, height)) = self.pixels(object) {
            let on_screen = bounds.width.max(bounds.height) * self.canvas.camera().zoom() * scale;
            let part = on_screen / f64::from(width.max(height)) * 100.0;
            let digits = if part < 10.0 { 1 } else { 0 };
            let part = format!("{part:.digits$}% of its pixels");
            lines.push(line("On screen", Some(part)));
        }
        if let Some(turn) = describe_turn(shown.turn) {
            lines.push(line("On the canvas", Some(turn.into())));
        }
        if self.workspace.is_flagged(shown.asset) {
            lines.push(line("Flag", Some("Flagged".into())));
        }
        Some((name, lines, remark))
    }

    pub fn inspector_panel(
        &self,
        theme: &Theme,
        window: &Window,
    ) -> Option<impl IntoElement + use<>> {
        if !self.inspector.is_open {
            return None;
        }
        let muted = theme.muted;
        let panel = div()
            .id("inspector")
            .w(px(WIDTH))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(theme.panel)
            .border_l_1()
            .border_color(theme.border)
            .text_xs();
        let Some((name, lines, remark)) = self.inspection(window.scale_factor().into()) else {
            let hint = match self.canvas.selection().ids().len() {
                0 => "Select a photo or video to see what is known about it.".into(),
                count => format!("{count} selected. Select one to see what is known about it."),
            };
            return Some(panel.child(div().text_color(muted).child(hint)));
        };
        let row = |line: Line| {
            let missing = line.value.is_none();
            let value = line.value.unwrap_or_else(|| "Not in the file".into());
            div()
                .flex()
                .flex_col()
                .child(div().text_color(muted).child(line.label))
                .child(
                    div()
                        .when(missing, |value| value.text_color(muted).italic())
                        .child(SharedString::from(value)),
                )
        };
        Some(
            panel
                .child(div().text_sm().child(SharedString::from(name)))
                .children(remark.map(|remark| div().text_color(muted).child(remark)))
                .children(lines.into_iter().map(row)),
        )
    }

    /// The panel as text, for tests.
    #[cfg(test)]
    pub fn inspected_text(&self) -> String {
        let Some((name, lines, remark)) = self.inspection(1.0) else {
            return String::new();
        };
        let lines = lines.into_iter().map(|line| {
            let value = line.value.unwrap_or_else(|| "?".into());
            format!("{}={value}", line.label)
        });
        let remark = remark.map(str::to_owned);
        let all: Vec<_> = [name].into_iter().chain(remark).chain(lines).collect();
        all.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use visual_manager_core::{
        details::{Origin, Shot},
        identity::{Catalog, Locator, Observation, Reconciled},
    };

    fn assets(count: usize) -> Vec<AssetId> {
        let mut catalog = Catalog::default();
        let mut add = |index| {
            let observed = catalog.observe(Observation {
                locator: Locator::new(format!("/{index}").into()),
                file_key: None,
                revision: None,
            });
            match observed {
                Reconciled::New { id, .. } => id,
                other => panic!("{other:?}"),
            }
        };
        (0..count).map(&mut add).collect()
    }

    /// Each asset at a path of its own.
    fn file(asset: AssetId) -> Option<(AssetId, &'static Path)> {
        let path: &str = Box::leak(format!("/{asset:?}").into_boxed_str());
        Some((asset, Path::new(path)))
    }

    fn revision(size: u64) -> Fingerprint {
        Fingerprint {
            volume: 1,
            file: 1,
            size,
            modified_ns: 0,
            changed_ns: 0,
        }
    }

    fn details(size: u64) -> Details {
        Details {
            fingerprint: revision(size),
            format: "JPEG".into(),
            width: 1,
            height: 1,
            origin: Origin::Image,
            profile: None,
            shot: Shot::default(),
            video: None,
        }
    }

    #[test]
    fn only_the_latest_selection_is_ever_shown() {
        let ids = assets(4);
        let mut inspector = Inspector::default();
        assert!(inspector.follow(None, None).is_none());
        let first = inspector.follow(file(ids[0]), None).unwrap();
        assert!(inspector.follow(file(ids[0]), None).is_none(), "once");
        let second = inspector.follow(file(ids[1]), None).unwrap();
        assert!(first.cancelled.load(Ordering::Relaxed));
        // Two are on their way, so the last one of many has to wait.
        assert!(inspector.follow(file(ids[2]), None).is_none());
        assert!(inspector.follow(file(ids[3]), None).is_none());
        assert!(second.cancelled.load(Ordering::Relaxed));
        assert!(inspector.finish(second.ticket, Ok(details(2))));
        assert_eq!(inspector.state, State::Reading);
        let last = inspector.follow(file(ids[3]), None).unwrap();
        assert!(inspector.finish(last.ticket, Ok(details(3))));
        assert!(inspector.finish(first.ticket, Ok(details(1))));
        assert_eq!(inspector.state, State::Known(Box::new(details(3))));
        assert!(!inspector.finish(last.ticket, Ok(details(4))), "once");

        // The IDs of another workspace may be the same.
        inspector.reset();
        assert_eq!(inspector.state, State::Reading);

        // Back to one that was cancelled.
        let again = inspector.follow(file(ids[0]), None).unwrap();
        assert_eq!(inspector.state, State::Reading);
        drop(inspector);
        assert!(again.cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn another_revision_is_read_once_and_the_old_one_stays_until_then() {
        let [asset] = assets(1)[..] else { panic!() };
        let mut inspector = Inspector::default();
        let read = inspector.follow(file(asset), Some(revision(1))).unwrap();
        // The preview noticed the change first.
        assert!(inspector.follow(file(asset), Some(revision(2))).is_none());
        inspector.finish(read.ticket, Ok(details(1)));
        let read = inspector.follow(file(asset), Some(revision(2))).unwrap();
        assert_eq!(inspector.state, State::Known(Box::new(details(1))));
        assert!(inspector.follow(file(asset), Some(revision(2))).is_none());
        inspector.finish(read.ticket, Ok(details(2)));
        assert!(inspector.follow(file(asset), Some(revision(2))).is_none());
        // A failure is not repeated until the file changes.
        let read = inspector.follow(file(asset), Some(revision(3))).unwrap();
        inspector.finish(read.ticket, Err(MediaError::Corrupt));
        assert!(inspector.follow(file(asset), Some(revision(3))).is_none());
        assert!(inspector.follow(file(asset), None).is_none());
        // The panel may be ahead of the previews.
        let read = inspector.follow(file(asset), Some(revision(4))).unwrap();
        inspector.finish(read.ticket, Ok(details(5)));
        assert!(inspector.follow(file(asset), Some(revision(4))).is_none());
        assert!(inspector.follow(file(asset), Some(revision(5))).is_none());
        inspector.recheck();
        assert!(inspector.follow(file(asset), None).is_some());
    }

    #[test]
    fn a_file_that_does_not_answer_is_asked_once() {
        let ids = assets(2);
        let mut inspector = Inspector::default();
        let hung = inspector.follow(file(ids[0]), None).unwrap();
        // The user looks at another window, and opens the panel again.
        inspector.recheck();
        assert!(inspector.follow(file(ids[0]), None).is_none());
        inspector.reset();
        assert!(inspector.follow(file(ids[0]), None).is_none());
        let other = inspector
            .follow(file(ids[1]), None)
            .expect("room for others");
        inspector.finish(other.ticket, Ok(details(2)));
        assert!(inspector.follow(file(ids[0]), None).is_none());
        // It is somewhere else now, so nobody waits for the old place.
        let moved = Some((ids[0], Path::new("/elsewhere")));
        let read = inspector.follow(moved, None).unwrap();
        inspector.finish(hung.ticket, Ok(details(1)));
        assert_eq!(inspector.state, State::Reading);
        inspector.finish(read.ticket, Ok(details(3)));
        assert_eq!(inspector.state, State::Known(Box::new(details(3))));
    }

    #[test]
    fn looking_again_does_not_lose_what_is_on_its_way() {
        let [asset] = assets(1)[..] else { panic!() };
        let mut inspector = Inspector::default();
        let read = inspector.follow(file(asset), None).unwrap();
        inspector.recheck();
        assert!(inspector.follow(file(asset), None).is_none());
        inspector.finish(read.ticket, Ok(details(1)));
        assert_eq!(inspector.state, State::Known(Box::new(details(1))));
        assert!(
            inspector.follow(file(asset), None).is_some(),
            "and then again"
        );
    }
}
