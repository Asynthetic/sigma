//! Plays the selected video in its place on the canvas.
//!
//! [`Session`] decides what should happen, and this module carries it out:
//! [`WorkspaceView::follow_video`] runs with every frame, compares the session with
//! the selection, the screen and the player, and gives the player its orders. So
//! nothing that removes, hides or replaces an object has to know about playback.
//!
//! # Rules
//!
//! | What happens | Playback |
//! | --- | --- |
//! | Another selection, or none; the object, its folder or the window goes away | stops |
//! | The file changes, cannot be read any more or cannot be decoded | stops, and says why |
//! | The object leaves the screen, or the window is covered or minimized | pauses, and stops after [`PARK`](visual_manager_core::playback::PARK) |
//! | Another window becomes active | goes on. GPUI draws at 30 frames per second then |
//! | The last frame was shown | pauses there. Playing again starts over |
//!
//! Stopping shows the poster again and never waits: the thread of the player ends
//! on its own and is only counted until then.
//!
//! # Budget
//!
//! It is separate from that of the previews, because those are given up and loaded
//! again as needed, while a player holds all of its frames at once.
//!
//! - A surface has the size that the object takes on screen, in four steps, and at
//!   most that of a 4K frame: 12 MiB. A player has at most [`SURFACES`] of them,
//!   which makes 119 MiB. Its decoder holds frames of its own on top. Playing 4K
//!   took about 160 MiB in all.
//! - One player is open. One more may be closing, and a third waits for it.
//! - While the size changes, frames of both sizes are in the queue.

use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Context, InteractiveElement, Pixels, Subscription, Task, TextAlign, TextRun,
    Window, fill, point, px, size,
};
use visual_manager_core::{
    geometry::{Point, Rect, Size},
    playback::{
        Followed, Length, MAX_SURFACE_PIXELS, Observed, Order, Session, Subject, Tap, surface_side,
    },
    previews::Source,
    scene::ObjectId,
};
use visual_manager_video::{
    MediaError,
    player::{Options, Player, SURFACES, Stats, blank},
};

use crate::{
    desktop::{ReturnToPoster, SeekBack, SeekForward, TogglePlayback},
    pictures,
    view::WorkspaceView,
};

/// How long the zoom has to stay before surfaces get another size.
const SETTLED: Duration = Duration::from_millis(300);
/// The playhead moves at least this often, however long a frame is shown.
const PLAYHEAD: Duration = Duration::from_millis(100);
/// GPUI's texture cache gives up what was not used for a second, but only when it
/// makes another texture.
const FORGOTTEN: Duration = Duration::from_millis(1_200);
/// Between looks at whether a thread has ended. It doubles with every look.
const FIRST_LOOK: Duration = Duration::from_millis(10);
const SLOWEST_LOOK: Duration = Duration::from_secs(1);

const BAR_HEIGHT: f64 = 28.0;
/// Between the bar and the edges of the object. The handles at its corners reach
/// as far.
const BAR_GAP: f64 = 8.0;
const MAX_BAR_WIDTH: f64 = 640.0;
/// On anything smaller, the bar would hide the video, and a track would be too
/// short to find a place on it.
const MIN_BAR_WIDTH: f64 = 140.0;
const MIN_VIDEO_HEIGHT: f64 = 72.0;
const BUTTON_WIDTH: f64 = 32.0;
/// Between the track and the end of a bar without the time.
const TRACK_GAP: f64 = 12.0;
const TIME_WIDTH: f64 = 104.0;
/// A narrower bar leaves out the time, so that the track is of some use.
const MIN_WIDTH_WITH_TIME: f64 = 240.0;
const TEXT_SIZE: Pixels = px(11.0);

pub struct Playback {
    session: Session,
    player: Option<Player>,
    /// Threads of players that were let go.
    closing: Vec<JoinHandle<()>>,
    /// Longest side of the surfaces of the player.
    side: u32,
    turn: u8,
    hdr: bool,
    /// Learned from the player, and still true without it.
    length: Option<(Subject, Length)>,
    /// Why the video of an object has stopped.
    trouble: Option<(ObjectId, &'static str)>,
    /// The window is covered or minimized.
    covered: bool,
    tap: Tap,
    /// A frame callback is on its way.
    ticking: bool,
    /// When the player last had something drawn.
    drawn_at: Instant,
    /// Metal may still have textures of a closed player.
    leftovers: bool,
    /// The next frame draws something else to get rid of them.
    flush: bool,
    reaping: Option<Task<()>>,
    flushing: Option<Task<()>>,
    parking: Option<Task<()>>,
    resizing: Option<Task<()>>,
    _visibility: Subscription,
}

impl Playback {
    pub fn new(window: &mut Window, cx: &mut Context<WorkspaceView>) -> Self {
        let visibility = cx.observe_window_visibility(window, |view, visibility, window, cx| {
            view.cover(!visibility.is_visible(), window, cx);
        });
        Self {
            session: Session::default(),
            player: None,
            closing: Vec::new(),
            side: 0,
            turn: 0,
            hdr: false,
            length: None,
            trouble: None,
            covered: false,
            tap: Tap::default(),
            ticking: false,
            drawn_at: Instant::now(),
            leftovers: false,
            flush: false,
            reaping: None,
            flushing: None,
            parking: None,
            resizing: None,
            _visibility: visibility,
        }
    }

    /// Shows the poster again and lets go of the player.
    pub fn stop(&mut self) {
        self.session.stop();
        self.trouble = None;
        if self.session.next(Observed::default()) == Some(Order::Close) {
            self.close();
        }
    }

    fn close(&mut self) {
        let Some(player) = self.player.take() else {
            return self.session.closed();
        };
        self.leftovers |= player.shown().is_some();
        self.hdr = false;
        self.resizing = None;
        match player.close() {
            Some(thread) => self.closing.push(thread),
            None => self.session.closed(),
        }
    }

    /// Whether a frame of the player takes the place of the poster.
    pub fn shows(&self, object: ObjectId) -> bool {
        self.session.subject().is_some_and(|s| s.object == object)
            && self.player.as_ref().is_some_and(|p| p.shown().is_some())
    }

    /// The last frame is on screen.
    fn has_ended(&self) -> bool {
        self.player.as_ref().is_some_and(|player| {
            player.has_ended() && !player.is_waiting() && player.failure().is_none()
        })
    }

    fn length(&self, subject: Subject) -> Length {
        let known = self.length.filter(|(known, _)| *known == subject);
        known.map_or(Length::Unread, |(_, length)| length)
    }

    /// The time that the player is at.
    fn clock(&self) -> Duration {
        match (self.length, self.has_ended()) {
            // The last frame begins before the end.
            (Some((_, Length::Known(length))), true) => length,
            _ => self.picture_time(),
        }
    }

    /// The time to step from. The sound may go on after the last frame, and a seek
    /// may lead beyond it, but the picture stays.
    fn picture_time(&self) -> Duration {
        let Some(player) = &self.player else {
            return Duration::ZERO;
        };
        let last = player.shown().filter(|_| self.has_ended());
        last.map_or_else(|| player.position(Instant::now()), |shown| shown.time)
    }

    fn observed(&self) -> Observed {
        let length = self.session.subject().map(|subject| self.length(subject));
        Observed {
            length: length.unwrap_or_default(),
            waiting: self.player.as_ref().is_some_and(Player::is_waiting),
        }
    }

    /// Takes in what the player has found out. Returns why it cannot go on.
    fn inspect(&mut self) -> Option<&'static str> {
        let (player, subject) = (self.player.as_ref()?, self.session.subject()?);
        if let Some(probe) = player.probe() {
            if probe.fingerprint != subject.fingerprint {
                return Some(describe(MediaError::ChangedWhileReading));
            }
            self.hdr = probe.color.is_hdr();
            let length = probe.duration.map_or(Length::Unknown, Length::Known);
            self.length = Some((subject, length));
        }
        // The frames before the failure are still good.
        if player.has_ended()
            && let Some(error) = player.failure()
        {
            return Some(describe(error));
        }
        if player.is_playing() && self.has_ended() {
            self.session.pause();
        }
        None
    }

    // The scripted session in `watch.rs` looks at the rest.

    #[cfg(feature = "workloads")]
    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }

    #[cfg(feature = "workloads")]
    pub fn trouble(&self) -> Option<&'static str> {
        self.trouble.map(|(_, reason)| reason)
    }

    #[cfg(feature = "workloads")]
    pub fn players(&self) -> (usize, usize) {
        self.session.players()
    }
}

fn describe(error: MediaError) -> &'static str {
    match error {
        MediaError::Unavailable(_) => "unavailable",
        MediaError::ChangedWhileReading => "changed on disk",
        MediaError::Unsupported => "cannot be played",
        MediaError::TooLarge => "too large to play",
        MediaError::Corrupt | MediaError::Cancelled => "damaged",
    }
}

/// State of the video, which every frame brings up to date.
impl WorkspaceView {
    /// The only selected object, if it shows a video that can play. This is the one
    /// place that decides it. Whatever hides an object without removing it, such as
    /// a filter, has to answer `None` here, and playback stops with the next frame.
    fn subject(&self) -> Option<Subject> {
        if self.comparing.is_some() {
            return None;
        }
        let &[object] = self.canvas.selection().ids() else {
            return None;
        };
        let asset = self.asset(object)?;
        let is_video = pictures::is_video(self.locator(object)?.as_path());
        // Without a poster, the remark already says why.
        if !is_video || self.remark(object).is_some() {
            return None;
        }
        Some(Subject {
            object,
            asset,
            fingerprint: self.poster(object)?.fingerprint,
        })
    }

    /// What the poster was made from. While the object has just been turned, that is
    /// known from how it was before.
    fn poster(&self, object: ObjectId) -> Option<&Source> {
        let shown = self.shown(object)?;
        let mut all = std::iter::once(shown).chain(shown.others());
        all.find_map(|shown| self.previews.source(shown))
    }

    /// Clockwise quarter turns, 0 to 3, that the user has given the object.
    fn turn(&self, object: ObjectId) -> u8 {
        let shown = self.shown(object);
        shown.map_or(0, |shown| (shown.turn.degrees() / 90) as u8)
    }

    /// Bounds of an object on the canvas in points.
    fn on_screen(&self, object: ObjectId) -> Option<Rect> {
        let object = self.workspace.scene().get(object)?;
        Some(self.canvas.camera().project(object.bounds))
    }

    fn is_visible(&self, object: ObjectId) -> bool {
        let Size { width, height } = self.canvas.viewport();
        let viewport = Rect::new(0.0, 0.0, width, height);
        let bounds = self.on_screen(object);
        bounds.is_some_and(|bounds| bounds.intersects(viewport))
    }

    /// What commands act on. A video out of sight would only pause again.
    fn target(&self) -> Option<Subject> {
        let subject = self.subject()?;
        self.is_visible(subject.object).then_some(subject)
    }

    /// Longest side of the surfaces that suit the size of the object.
    fn wanted_side(&self, object: ObjectId, scale: f64, before: Option<u32>) -> u32 {
        let side = |bounds: Rect| bounds.width.max(bounds.height) * scale;
        let needed = self.on_screen(object).map_or(0.0, side);
        let source = self.poster(object);
        let media = source.map_or((1, 1), |source| (source.width, source.height));
        surface_side(media, needed, before)
    }

    /// The window was covered or minimized, or is no longer.
    fn cover(&mut self, covered: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.playback.covered = covered;
        // Nothing is drawn while it is covered, so this cannot wait for a frame.
        self.follow_video(window, cx);
        cx.notify();
    }

    /// Brings the player in line with everything else.
    pub fn follow_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.playback.session.subject();
        let selected = self.subject();
        if self.playback.session.follow(selected) != Followed::Kept
            && let Some(before) = before
            && self.canvas.selection().ids() == [before.object]
            && self.asset(before.object) == Some(before.asset)
            && self.remark(before.object).is_none()
        {
            // It is still selected and has no other excuse.
            self.fail(describe(MediaError::ChangedWhileReading));
        }
        if let Some(subject) = self.playback.session.subject() {
            let visible = !self.playback.covered && self.is_visible(subject.object);
            // Playing after the end starts over, even if that takes another player.
            let clock = match self.playback.has_ended() {
                true => Duration::ZERO,
                false => self.playback.clock(),
            };
            let now = cx.background_executor().now();
            self.playback.session.look(visible, clock, now);
        }
        self.drive(window);
        if let Some(reason) = self.playback.inspect() {
            self.fail(reason);
        }
        self.drive(window);
        self.reshape(window, cx);
        self.look_after(window, cx);
        self.keep_ticking(window, cx);
    }

    /// Stops and says why. Another look at the file brings the poster up to date.
    fn fail(&mut self, reason: &'static str) {
        let object = self.playback.session.subject().map(|s| s.object);
        let object = object.or(self.canvas.selection().ids().first().copied());
        self.playback.session.stop();
        self.playback.trouble = object.map(|object| (object, reason));
        self.previews.recheck();
    }

    /// Carries out the orders of the session. None of them waits.
    fn drive(&mut self, window: &Window) {
        let now = Instant::now();
        while let Some(order) = self.playback.session.next(self.playback.observed()) {
            match (order, &mut self.playback.player) {
                (Order::Close, _) => self.playback.close(),
                (Order::Open(subject), _) => {
                    let Some(locator) = self.locator(subject.object) else {
                        self.playback.session.stop();
                        continue;
                    };
                    let path = locator.as_path().to_owned();
                    let scale = window.scale_factor().into();
                    let side = self.wanted_side(subject.object, scale, None);
                    let turn = self.turn(subject.object);
                    let options = Options {
                        max_pixel: side,
                        turn,
                        ..Options::default()
                    };
                    (self.playback.side, self.playback.turn) = (side, turn);
                    self.playback.player = Some(Player::open(path, options));
                }
                (Order::Seek(to), Some(player)) => player.seek(to),
                (Order::Play, Some(player)) => player.play(now),
                (Order::Pause, Some(player)) => player.pause(now),
                (_, None) => {}
            }
        }
    }

    /// Follows the turn of the object at once, and its size on screen when that has
    /// settled. Neither opens the file again.
    fn reshape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(subject) = self.playback.session.subject() else {
            return;
        };
        let (side, turn) = (self.playback.side, self.turn(subject.object));
        let Some(player) = &mut self.playback.player else {
            return;
        };
        if turn != self.playback.turn {
            self.playback.turn = turn;
            player.reshape(side, turn, Instant::now());
        }
        let scale = window.scale_factor().into();
        if self.wanted_side(subject.object, scale, Some(side)) == side {
            self.playback.resizing = None;
        } else if self.playback.resizing.is_none() {
            self.playback.resizing = Some(cx.spawn_in(window, async move |view, cx| {
                cx.background_executor().timer(SETTLED).await;
                let _ = view.update_in(cx, |view, window, cx| {
                    view.playback.resizing = None;
                    let Some(subject) = view.playback.session.subject() else {
                        return;
                    };
                    let scale = window.scale_factor().into();
                    let side = view.wanted_side(subject.object, scale, Some(view.playback.side));
                    let turn = view.playback.turn;
                    view.playback.side = side;
                    if let Some(player) = &mut view.playback.player {
                        player.reshape(side, turn, Instant::now());
                    }
                    cx.notify();
                });
            }));
        }
    }

    /// Starts what has to happen later without anybody drawing a frame.
    fn look_after(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.playback.closing.is_empty() && self.playback.reaping.is_none() {
            self.playback.reaping = Some(cx.spawn(async move |view, cx| {
                let mut pause = FIRST_LOOK;
                loop {
                    cx.background_executor().timer(pause).await;
                    pause = (pause * 2).min(SLOWEST_LOOK);
                    if !matches!(view.update(cx, Self::reap), Ok(true)) {
                        break;
                    }
                }
            }));
        }
        if std::mem::take(&mut self.playback.leftovers) {
            self.playback.flushing = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(FORGOTTEN).await;
                let _ = view.update(cx, |view, cx| {
                    view.playback.flush = true;
                    cx.notify();
                });
            }));
        }
        let parks_at = self.playback.session.parks_at();
        if parks_at.is_none() {
            self.playback.parking = None;
        } else if let Some(at) = parks_at
            && self.playback.parking.is_none()
        {
            let left = at.saturating_duration_since(cx.background_executor().now());
            self.playback.parking = Some(cx.spawn_in(window, async move |view, cx| {
                cx.background_executor().timer(left).await;
                let _ = view.update_in(cx, |view, window, cx| {
                    view.playback.parking = None;
                    view.follow_video(window, cx);
                    cx.notify();
                });
            }));
        }
    }

    /// Forgets threads that have ended. Returns whether there are others.
    fn reap(&mut self, cx: &mut Context<Self>) -> bool {
        let playback = &mut self.playback;
        let ended = playback
            .closing
            .extract_if(.., |thread| thread.is_finished());
        let ended = ended.count();
        for _ in 0..ended {
            playback.session.closed();
        }
        if ended > 0 {
            cx.notify(); // Another player may be waiting for it.
        }
        let more = !playback.closing.is_empty();
        if !more {
            playback.reaping = None;
        }
        more
    }

    /// Asks for the next frame of the display while the player may have something
    /// new for it.
    fn keep_ticking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let player = self.playback.player.as_ref();
        let busy = player.is_some_and(|player| player.is_playing() || player.is_waiting());
        if busy && !std::mem::replace(&mut self.playback.ticking, true) {
            let view = cx.entity();
            window.on_next_frame(move |window, cx| {
                view.update(cx, |view, cx| view.tick(window, cx));
            });
        }
    }

    /// Runs before each frame of the display. Draws only if that shows something.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.playback.ticking = false;
        let Some(player) = &mut self.playback.player else {
            return;
        };
        let now = Instant::now();
        let is_new = player.advance(now).is_some();
        // The playhead stands still while it waits, perhaps for a disk that hangs.
        let moves = !player.is_waiting() && now - self.playback.drawn_at >= PLAYHEAD;
        if is_new || player.has_ended() || moves {
            self.playback.drawn_at = now;
            // Drawing follows the video as well.
            cx.notify();
        } else {
            self.follow_video(window, cx);
        }
    }
}

/// What the user can do.
impl WorkspaceView {
    /// Adds the commands that have a target now. The menu shows the others as
    /// unavailable.
    pub fn video_commands<E: InteractiveElement>(&self, div: E, cx: &mut Context<Self>) -> E {
        let mut div = div;
        if self.target().is_some() {
            div = div
                .on_action(cx.listener(|view, _: &TogglePlayback, _, cx| view.toggle_video(cx)))
                .on_action(cx.listener(|view, _: &SeekBack, _, cx| view.step_video(false, cx)))
                .on_action(cx.listener(|view, _: &SeekForward, _, cx| view.step_video(true, cx)));
        }
        if self.playback.session.subject().is_some() {
            div = div.on_action(cx.listener(|view, _: &ReturnToPoster, _, cx| {
                view.playback.stop();
                cx.notify();
            }));
        }
        div
    }

    pub fn toggle_video(&mut self, cx: &mut Context<Self>) {
        let Some(subject) = self.target() else {
            return;
        };
        self.playback.trouble = None;
        let ended = self.playback.has_ended();
        let session = &mut self.playback.session;
        match session.subject() == Some(subject) && session.is_playing() {
            true => session.pause(),
            false => session.play(subject, ended),
        }
        cx.notify();
    }

    pub fn step_video(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(subject) = self.target() else {
            return;
        };
        self.playback.trouble = None;
        let (from, length) = (self.playback.picture_time(), self.playback.length(subject));
        let session = &mut self.playback.session;
        session.step(subject, forward, from, length);
        cx.notify();
    }

    /// The space bar went down, for the first time since it was up.
    pub fn space_down(&mut self, cx: &mut Context<Self>) {
        if self.canvas.is_idle() {
            self.playback.tap.down(cx.background_executor().now());
        }
    }

    pub fn space_up(&mut self, cx: &mut Context<Self>) {
        if self.playback.tap.up(cx.background_executor().now()) {
            self.toggle_video(cx);
        }
    }

    /// The space bar is held for something else than a tap.
    pub fn spoil_tap(&mut self) {
        self.playback.tap.spoil();
    }

    /// Takes a press of the left button on the bar, so that the canvas does not see
    /// it.
    pub fn press_video(&mut self, at: Point, cx: &mut Context<Self>) -> bool {
        let Some((subject, controls)) = self.controls() else {
            return false;
        };
        if !controls.bar.contains(at) {
            return false;
        }
        let length = self.playback.length(subject);
        if controls.button.contains(at) {
            self.toggle_video(cx);
        } else if controls.track.contains(at) && length != Length::Unknown {
            self.playback.trouble = None;
            let clock = self.playback.clock();
            let session = &mut self.playback.session;
            session.grab(subject, controls.part(at), clock, length);
        }
        true
    }

    /// Follows the pointer during a drag along the track, wherever it is. Returns
    /// whether there is one.
    pub fn drag_video(&mut self, at: Point, pressed: bool) -> bool {
        if !self.playback.session.is_scrubbing() {
            return false;
        }
        match self.controls() {
            // The button came up without telling the window.
            _ if !pressed => self.playback.session.let_go(),
            Some((_, controls)) => self.playback.session.drag(controls.part(at)),
            None => {}
        }
        true
    }

    /// Ends a drag along the track where it is. Returns whether there was one.
    pub fn release_video(&mut self) -> bool {
        let scrubbing = self.playback.session.is_scrubbing();
        self.playback.session.let_go();
        scrubbing
    }

    /// Ends a drag along the track where it began. Returns whether there was one.
    pub fn cancel_video(&mut self) -> bool {
        self.playback.session.cancel()
    }
}

/// What the user sees.
impl WorkspaceView {
    /// Something to say about the video of the only selected object.
    pub fn video_remark(&self, object: ObjectId) -> Option<&'static str> {
        let trouble = self.playback.trouble.filter(|(of, _)| *of == object);
        let hdr = self.playback.hdr && self.playback.shows(object);
        let session = &self.playback.session;
        let waits = session.is_held_up() && session.subject().is_some_and(|s| s.object == object);
        trouble
            .map(|(_, reason)| reason)
            .or(waits.then_some("waiting for other videos to close"))
            .or(hdr.then_some("HDR shown as SDR"))
    }

    /// Players and their memory, for the diagnostics in the status bar.
    pub fn video_diagnostics(&self) -> String {
        let (open, closing) = self.playback.session.players();
        let shown = self.playback.player.as_ref().and_then(Player::shown);
        let (width, height) = shown.map(|shown| shown.size()).unwrap_or_default();
        let Stats { shown, dropped, .. } = self
            .playback
            .player
            .as_ref()
            .map(Player::stats)
            .unwrap_or_default();
        // 12 bits per pixel.
        let mib = |pixels: u64| (pixels * 3 / 2 * SURFACES as u64) >> 20;
        format!(
            "{open} open · {closing} closing · {width} × {height} · {} of {} MiB · \
             {shown} shown · {dropped} dropped",
            mib(u64::from(width) * u64::from(height)),
            mib(MAX_SURFACE_PIXELS),
        )
    }

    /// The bar on the selected video, if there is room for it.
    fn controls(&self) -> Option<(Subject, Controls)> {
        let subject = self.subject()?;
        let bounds = self.on_screen(subject.object)?;
        Some((subject, Controls::new(bounds, self.canvas.viewport())?))
    }

    pub fn has_controls(&self) -> bool {
        self.controls().is_some()
    }

    /// The window position of a place on the track.
    #[cfg(any(test, feature = "workloads"))]
    pub fn on_track(&self, part: f64) -> Option<gpui::Point<Pixels>> {
        let track = self.controls()?.1.track;
        let x = track.origin.x + track.width * part;
        let y = track.origin.y + track.height / 2.0;
        // The toolbar is above the canvas.
        Some(point(px(x as f32), px(y as f32 + 40.0)))
    }

    /// The only selected object will not get a poster.
    #[cfg(feature = "workloads")]
    pub fn is_unplayable(&self) -> bool {
        let &[object] = self.canvas.selection().ids() else {
            return true;
        };
        self.remark(object).is_some()
    }

    /// The proportions of the frame on screen. Right after the object was turned,
    /// that is still one from before.
    pub fn video_size(&self, object: ObjectId) -> Option<(u32, u32)> {
        let frame = self.playback.player.as_ref()?.shown()?.size();
        Some(lying_like(self.pixels(object)?, frame))
    }

    /// Draws the frame of the player over `area`, if it has one for this object.
    /// Surfaces must stay outside of layers: within one, they would cover all that
    /// is painted after them.
    pub fn paint_video(&self, object: ObjectId, area: Bounds<Pixels>, window: &mut Window) -> bool {
        let player = self.playback.player.as_ref();
        let shown = player.and_then(Player::shown);
        let Some(shown) = shown.filter(|_| self.playback.shows(object)) else {
            return false;
        };
        window.paint_surface(area, shown.surface.clone());
        true
    }

    /// Makes Metal let go of the frames of a closed player. Has to run before
    /// anything is painted over the canvas at `origin`.
    pub fn flush_video(&mut self, origin: gpui::Point<Pixels>, window: &mut Window) {
        if !std::mem::take(&mut self.playback.flush) {
            return;
        }
        // Frames of another player have the same effect.
        let playing = self.playback.player.as_ref();
        if playing.is_none_or(|player| player.shown().is_none())
            && let Ok(blank) = blank()
        {
            window.paint_surface(Bounds::new(origin, size(px(1.0), px(1.0))), blank);
        }
    }

    pub fn paint_controls(&self, origin: gpui::Point<Pixels>, window: &mut Window, cx: &mut App) {
        let playback = &self.playback;
        // The canvas has learned its size after `follow_video` has looked.
        if let Some(subject) = playback.session.subject()
            && !playback.covered
            && self.is_visible(subject.object) == playback.session.parks_at().is_some()
        {
            window.on_next_frame(|window, _| window.refresh());
        }
        let Some((subject, controls)) = self.controls() else {
            return;
        };
        let (clock, length) = (playback.clock(), playback.length(subject));
        let session = &playback.session;
        let place = |rect: Rect| Bounds {
            origin: origin + point(px(rect.origin.x as f32), px(rect.origin.y as f32)),
            size: size(px(rect.width as f32), px(rect.height as f32)),
        };
        let quad = |rect: Rect, color: gpui::Hsla, radius: f32, window: &mut Window| {
            let mut quad = fill(place(rect), color);
            quad.corner_radii = px(radius).into();
            window.paint_quad(quad);
        };
        let white = gpui::white();
        quad(controls.bar, gpui::black().opacity(0.65), 6.0, window);

        let track = controls.track;
        let middle = track.origin.y + track.height / 2.0;
        let line = |width| Rect::new(track.origin.x, middle - 1.5, width, 3.0);
        quad(line(track.width), white.opacity(0.3), 1.5, window);
        if length != Length::Unknown {
            let done = track.width * session.part(subject, clock, length).clamp(0.0, 1.0);
            quad(line(done), white, 1.5, window);
            let head = Rect::new(track.origin.x + done - 5.0, middle - 5.0, 10.0, 10.0);
            quad(head, white, 5.0, window);
        }

        let font = window.text_style().font();
        let mut text = |text: String, area: Rect, window: &mut Window| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: white,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let system = window.text_system().clone();
            let line = system.shape_line(text.into(), TEXT_SIZE, &[run], None);
            let area = place(area);
            let left = area.origin.x + (area.size.width - line.width()) / 2.0;
            // Glyphs that cannot be rasterized are skipped; nothing to recover.
            let _ = line.paint(
                point(left, area.origin.y),
                area.size.height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        };
        let button = controls.button;
        if session.is_playing() && session.subject() == Some(subject) {
            let left = button.origin.x + button.width / 2.0;
            for x in [left - 4.0, left + 1.0] {
                quad(Rect::new(x, middle - 5.0, 3.0, 10.0), white, 0.5, window);
            }
        } else {
            text("▶".into(), button, window);
        }
        let trouble = playback.trouble.filter(|(of, _)| *of == subject.object);
        let time = match (trouble, length) {
            (Some((_, reason)), _) => reason.into(),
            (None, Length::Known(length)) => {
                let at = session.position(subject, clock, Length::Known(length));
                format!("{} / {}", clock_text(at), clock_text(length))
            }
            (None, _) => clock_text(session.position(subject, clock, length)),
        };
        if let Some(area) = controls.time {
            text(time, area, window);
        }
    }
}

/// `media`, or its sides swapped if that is closer to the proportions of `frame`. A
/// frame has even sides, so one that is almost square can be off by a pixel.
fn lying_like(media: (u32, u32), frame: (u32, u32)) -> (u32, u32) {
    let aspect = |(width, height): (u32, u32)| (f64::from(width) / f64::from(height)).ln();
    match aspect(frame) * aspect(media) < 0.0 && frame.0.abs_diff(frame.1) > 2 {
        true => (media.1, media.0),
        false => media,
    }
}

/// Where the parts of the bar are. It has the same size at any zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Controls {
    bar: Rect,
    button: Rect,
    track: Rect,
    time: Option<Rect>,
}

impl Controls {
    /// At the bottom of the part of the object that is on screen.
    fn new(object: Rect, viewport: Size) -> Option<Self> {
        let (left, top) = (object.origin.x.max(0.0), object.origin.y.max(0.0));
        let right = object.right().min(viewport.width);
        let bottom = object.bottom().min(viewport.height);
        let width = (right - left - 2.0 * BAR_GAP).min(MAX_BAR_WIDTH);
        if width < MIN_BAR_WIDTH || bottom - top < MIN_VIDEO_HEIGHT {
            return None;
        }
        let x = (left + right - width) / 2.0;
        let y = bottom - BAR_GAP - BAR_HEIGHT;
        let part = |from: f64, width: f64| Rect::new(x + from, y, width, BAR_HEIGHT);
        let (time, rest) = match width >= MIN_WIDTH_WITH_TIME {
            true => (Some(part(width - TIME_WIDTH, TIME_WIDTH)), TIME_WIDTH),
            false => (None, TRACK_GAP),
        };
        Some(Self {
            bar: part(0.0, width),
            button: part(0.0, BUTTON_WIDTH),
            track: part(BUTTON_WIDTH, width - BUTTON_WIDTH - rest),
            time,
        })
    }

    /// The part of the track in front of a point, from 0 to 1.
    fn part(&self, at: Point) -> f64 {
        ((at.x - self.track.origin.x) / self.track.width).clamp(0.0, 1.0)
    }
}

/// Minutes and seconds, with hours if there are any.
fn clock_text(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        desktop::{
            Cancel, CloseWindow, FitAll, FitSelection, Remove, SelectAll, Undo, key_bindings,
        },
        view::tests::{Fixture, drag, finish, open_view},
    };
    use gpui::{
        Entity, KeyUpEvent, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    };
    use std::{fs, path::Path, thread};
    use visual_manager_core::playback::PARK;

    const NONE: Modifiers = Modifiers {
        control: false,
        alt: false,
        shift: false,
        platform: false,
        function: false,
    };

    fn clip(name: &str) -> std::path::PathBuf {
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("video/tests/fixtures");
        fixtures.join(name)
    }

    /// A folder with these clips, in the order of their names. The first is selected
    /// and fills the canvas.
    fn opened<'a>(
        clips: &[&str],
        cx: &'a mut TestAppContext,
    ) -> (Fixture, Entity<WorkspaceView>, &'a mut VisualTestContext) {
        let fixture = Fixture::new(0);
        for (index, name) in clips.iter().enumerate() {
            fs::copy(clip(name), fixture.0.join(format!("{index} {name}"))).unwrap();
        }
        let (view, cx) = shown_folder(&fixture, cx);
        (fixture, view, cx)
    }

    fn shown_folder<'a>(
        fixture: &Fixture,
        cx: &'a mut TestAppContext,
    ) -> (Entity<WorkspaceView>, &'a mut VisualTestContext) {
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        finish(&view, cx);
        select(&view, 0, cx);
        enlarge(&view, cx);
        until(&view, cx, "posters", |view| view.previews.is_settled());
        (view, cx)
    }

    fn select(view: &Entity<WorkspaceView>, index: usize, cx: &mut VisualTestContext) {
        view.update(cx, |view, cx| {
            let id = view.workspace.scene().objects()[index].id;
            view.canvas.select([id].into_iter().collect());
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// Puts the selection in the middle at 400%.
    fn enlarge(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        cx.dispatch_action(FitSelection);
        view.update(cx, |view, cx| {
            view.canvas.zoom_by(view.workspace.scene_mut(), 4.0);
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// One frame of the display.
    fn frame(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }

    /// Draws frames until something is true. Decoders work in real time.
    fn until(
        view: &Entity<WorkspaceView>,
        cx: &mut VisualTestContext,
        what: &str,
        reached: impl Fn(&WorkspaceView) -> bool,
    ) {
        let start = Instant::now();
        while !view.read_with(cx, |view, _| reached(view)) {
            assert!(start.elapsed().as_secs() < 20, "waited too long: {what}");
            thread::sleep(Duration::from_millis(2));
            frame(cx);
        }
    }

    /// Lets the threads of closed players end.
    fn reaped(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        let start = Instant::now();
        while view.read_with(cx, |view, _| view.playback.session.players().1) > 0 {
            assert!(start.elapsed().as_secs() < 20, "a thread does not end");
            thread::sleep(Duration::from_millis(2));
            cx.executor().advance_clock(SLOWEST_LOOK);
            cx.run_until_parked();
        }
    }

    fn players(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> (usize, usize) {
        view.read_with(cx, |view, _| {
            let (open, closing) = view.playback.session.players();
            assert_eq!(open == 1, view.playback.player.is_some());
            assert_eq!(closing, view.playback.closing.len());
            (open, closing)
        })
    }

    fn is_playing(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> bool {
        view.read_with(cx, |view, _| view.playback.session.is_playing())
    }

    /// The time of the frame on screen, in milliseconds.
    fn shown(view: &WorkspaceView) -> Option<u128> {
        let shown = view.playback.player.as_ref()?.shown()?;
        Some(shown.time.as_millis())
    }

    /// Shows a first frame and pauses.
    fn paused(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("k");
        until(view, cx, "a frame", |view| shown(view).is_some());
        cx.simulate_keystrokes("k");
        assert!(!is_playing(view, cx));
    }

    /// A window position on the track of the bar.
    fn on_track(
        view: &Entity<WorkspaceView>,
        part: f64,
        cx: &mut VisualTestContext,
    ) -> gpui::Point<Pixels> {
        view.read_with(cx, |view, _| view.on_track(part).expect("a bar"))
    }

    fn remark(view: &Entity<WorkspaceView>, cx: &mut VisualTestContext) -> Option<&'static str> {
        view.read_with(cx, |view, _| {
            view.video_remark(view.workspace.scene().objects()[0].id)
        })
    }

    #[gpui::test]
    fn a_selected_video_plays_pauses_and_returns_to_its_poster(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-1080p30.mp4", "h264.mkv"], cx);
        let available = |action: &dyn gpui::Action, cx: &mut VisualTestContext| {
            cx.update(|window, cx| window.is_action_available(action, cx))
        };
        assert_eq!(players(&view, cx), (0, 0), "selecting opens nothing");
        assert!(available(&TogglePlayback, cx) && !available(&ReturnToPoster, cx));

        cx.simulate_keystrokes("k");
        assert_eq!(players(&view, cx), (1, 0));
        until(&view, cx, "some frames", |view| shown(view) > Some(200));
        assert!(available(&ReturnToPoster, cx));
        cx.simulate_keystrokes("k");
        let still = view.read_with(cx, |view, _| shown(view));
        for _ in 0..20 {
            thread::sleep(Duration::from_millis(5));
            frame(cx);
        }
        assert_eq!(view.read_with(cx, |view, _| shown(view)), still);
        assert_eq!(players(&view, cx), (1, 0));

        cx.dispatch_action(ReturnToPoster);
        assert_eq!(view.read_with(cx, |view, _| shown(view)), None);
        reaped(&view, cx);
        assert_eq!(players(&view, cx), (0, 0));

        // Metal is made to forget the last frames, once.
        cx.executor().advance_clock(FORGOTTEN);
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(!view.playback.flush && !view.playback.leftovers);
        });

        // Nothing to play without a selection.
        cx.dispatch_action(Cancel);
        assert!(!available(&TogglePlayback, cx));
        cx.simulate_keystrokes("k l");
        assert_eq!(players(&view, cx), (0, 0));
    }

    #[gpui::test]
    fn the_end_pauses_and_playing_again_starts_over(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["h264.mp4"], cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "the end", |view| {
            !view.playback.session.is_playing()
        });
        let (last, clock, length) = view.read_with(cx, |view, _| {
            let length = view.playback.length.unwrap().1;
            (shown(view).unwrap(), view.playback.clock(), length)
        });
        assert_eq!(Length::Known(clock), length);
        assert!(last > 0);
        cx.simulate_keystrokes("k");
        until(&view, cx, "the beginning", |view| {
            shown(view).is_some_and(|at| at < last)
        });
        assert!(is_playing(&view, cx));
    }

    #[gpui::test]
    fn playing_starts_over_when_the_end_was_out_of_sight_for_long(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["h264.mp4"], cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "the end", |view| view.playback.has_ended());
        let last = view.read_with(cx, |view, _| shown(view).unwrap());
        let pan = |x: f64, cx: &mut VisualTestContext| {
            view.update(cx, |view, cx| {
                view.canvas
                    .pan(view.workspace.scene_mut(), Point { x, y: 0.0 });
                cx.notify();
            });
            cx.run_until_parked();
        };
        pan(9_000.0, cx);
        cx.executor().advance_clock(PARK);
        reaped(&view, cx);
        assert_eq!(players(&view, cx), (0, 0));
        pan(-9_000.0, cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "a frame", |view| shown(view).is_some());
        assert!(view.read_with(cx, |view, _| shown(view).unwrap()) < last);
        assert!(is_playing(&view, cx));
    }

    #[gpui::test]
    fn a_step_back_starts_at_the_picture_and_not_where_nothing_is(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["live.mkv"], cx);
        paused(&view, cx);
        let step = |key: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(key);
            until(&view, cx, "a frame", |view| {
                view.playback
                    .player
                    .as_ref()
                    .is_some_and(|p| !p.is_waiting())
            });
            view.read_with(cx, |view, _| {
                (shown(view).unwrap(), view.playback.clock().as_millis())
            })
        };
        let mut last = (0, 0);
        for _ in 0..4 {
            last = step("l", cx);
        }
        // Nobody knows how long this one is, only that it has less than 5 seconds.
        assert!(last.0 > 1_000 && last.0 == last.1, "{last:?}");
        assert_eq!(step("j", cx), (0, 0));
    }

    #[gpui::test]
    fn the_last_frame_gets_the_size_that_was_chosen_shortly_before(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-1080p30.mp4"], cx);
        let zoom = |factor, cx: &mut VisualTestContext| {
            view.update(cx, |view, cx| {
                view.canvas.zoom_by(view.workspace.scene_mut(), factor);
                cx.notify();
            });
            cx.run_until_parked();
        };
        zoom(0.2, cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "the last frames", |view| {
            let player = view.playback.player.as_ref();
            player.is_some_and(Player::is_fully_decoded)
        });
        zoom(5.0, cx);
        cx.executor().advance_clock(SETTLED);
        until(&view, cx, "the end", |view| {
            !view.playback.session.is_playing() && view.playback.has_ended()
        });
        view.read_with(cx, |view, _| {
            let player = view.playback.player.as_ref().unwrap();
            let (width, _) = player.shown().unwrap().size();
            assert_eq!(width, view.playback.side);
            assert!(width > 480);
        });
    }

    #[gpui::test]
    fn any_other_selection_stops_and_a_third_player_waits(cx: &mut TestAppContext) {
        let clips = ["h264.mp4", "h264.mkv", "h264.mov"];
        let (_fixture, view, cx) = opened(&clips, cx);
        cx.dispatch_action(FitAll);
        paused(&view, cx);
        select(&view, 1, cx);
        assert_eq!(players(&view, cx), (0, 1));
        cx.simulate_keystrokes("k");
        assert_eq!(players(&view, cx), (1, 1));
        select(&view, 2, cx);
        cx.simulate_keystrokes("k");
        // The clock of the executor stands still, so nobody has seen a thread end.
        assert_eq!(players(&view, cx), (0, 2));
        let waits =
            |view: &WorkspaceView| view.video_remark(view.workspace.scene().objects()[2].id);
        let reason = Some("waiting for other videos to close");
        assert_eq!(view.read_with(cx, |view, _| waits(view)), reason);
        assert!(is_playing(&view, cx));
        reaped(&view, cx);
        assert_eq!(players(&view, cx), (1, 0));
        assert_eq!(view.read_with(cx, |view, _| waits(view)), None);

        cx.dispatch_action(SelectAll);
        assert_eq!(players(&view, cx), (0, 1));
        reaped(&view, cx);
        select(&view, 0, cx);
        paused(&view, cx);
        cx.dispatch_action(Cancel);
        assert_eq!(players(&view, cx), (0, 1), "nothing is selected");
        reaped(&view, cx);
    }

    #[gpui::test]
    fn whatever_removes_the_object_stops_its_video(cx: &mut TestAppContext) {
        let (fixture, view, cx) = opened(&["h264.mp4"], cx);
        paused(&view, cx);
        cx.dispatch_action(Remove);
        assert_eq!(players(&view, cx), (0, 1));
        reaped(&view, cx);
        cx.dispatch_action(Undo);
        assert_eq!(players(&view, cx), (0, 0), "it does not start again");

        select(&view, 0, cx);
        paused(&view, cx);
        view.update(cx, |view, cx| view.open(fixture.0.clone(), cx));
        assert_eq!(players(&view, cx), (0, 1));
        finish(&view, cx);
        reaped(&view, cx);

        until(&view, cx, "a poster", |view| view.previews.is_settled());
        select(&view, 0, cx);
        paused(&view, cx);
        view.update(cx, |view, cx| view.empty(cx));
        assert_eq!(players(&view, cx), (0, 1));
        reaped(&view, cx);
    }

    #[gpui::test]
    fn closing_the_window_ends_the_thread(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["h264.mp4"], cx);
        paused(&view, cx);
        // The view is dropped with its window, and its player with it.
        let thread = view.update(cx, |view, _| {
            let player = view.playback.player.take().unwrap();
            player.close().unwrap()
        });
        until(&view, cx, "the end of the thread", |_| thread.is_finished());
        cx.dispatch_action(CloseWindow);
        let gone = view.downgrade();
        drop(view);
        cx.cx.run_until_parked();
        assert!(gone.upgrade().is_none());
    }

    #[gpui::test]
    fn out_of_sight_it_pauses_and_later_gives_up_the_player(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-1080p30.mp4"], cx);
        let pan = |x: f64, cx: &mut VisualTestContext| {
            view.update(cx, |view, cx| {
                let by = Point { x, y: 0.0 };
                view.canvas.pan(view.workspace.scene_mut(), by);
                cx.notify();
            });
            cx.run_until_parked();
        };
        cx.simulate_keystrokes("k");
        until(&view, cx, "a frame", |view| shown(view) > Some(100));
        pan(9_000.0, cx);
        assert!(!is_playing(&view, cx));
        cx.simulate_keystrokes("k");
        assert!(!is_playing(&view, cx), "nobody would see it");
        pan(-9_000.0, cx);
        cx.executor().advance_clock(PARK);
        cx.run_until_parked();
        assert_eq!(players(&view, cx), (1, 0), "it came back in time");

        let cover = |covered, cx: &mut VisualTestContext| {
            view.update_in(cx, |view, window, cx| view.cover(covered, window, cx));
            cx.run_until_parked();
        };
        cx.simulate_keystrokes("k");
        cover(true, cx);
        assert!(!is_playing(&view, cx));
        let at = view.read_with(cx, |view, _| view.playback.clock());
        cx.executor().advance_clock(PARK);
        cx.run_until_parked();
        assert_eq!(players(&view, cx).0, 0);
        reaped(&view, cx);

        // It goes on where it was.
        cover(false, cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "a frame", |view| shown(view).is_some());
        let first = view.read_with(cx, |view, _| shown(view)).unwrap();
        assert!(first + 40 >= at.as_millis(), "{first} {at:?}");
    }

    #[gpui::test]
    fn a_tap_of_the_space_bar_plays_and_holding_it_pans(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["h264.mp4"], cx);
        let space = Keystroke::parse("space").unwrap();
        let down = |cx: &mut VisualTestContext| {
            let event = gpui::KeyDownEvent {
                keystroke: Keystroke::parse("space").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            cx.simulate_event(event);
        };
        let up = |cx: &mut VisualTestContext| {
            cx.simulate_event(KeyUpEvent {
                keystroke: space.clone(),
            });
        };
        down(cx);
        down(cx); // Repeats while it is held.
        assert!(!is_playing(&view, cx));
        up(cx);
        assert!(is_playing(&view, cx));
        down(cx);
        up(cx);
        assert!(!is_playing(&view, cx));

        down(cx);
        cx.executor().advance_clock(Duration::from_millis(450));
        down(cx);
        up(cx);
        assert!(!is_playing(&view, cx), "it was held");

        // Even over the bar, a drag pans.
        let camera =
            |cx: &mut VisualTestContext| view.read_with(cx, |view, _| *view.canvas.camera());
        let before = camera(cx);
        let start = on_track(&view, 0.5, cx);
        down(cx);
        drag(cx, MouseButton::Left, start, (30., 0.));
        cx.simulate_mouse_up(start, MouseButton::Left, NONE);
        up(cx);
        assert_ne!(camera(cx), before);
        assert!(!is_playing(&view, cx), "the pointer was used");
    }

    #[gpui::test]
    fn letters_only_type_in_the_find_bar(cx: &mut TestAppContext) {
        let (fixture, view, cx) = opened(&["h264.mp4"], cx);
        fs::write(fixture.0.join("jkl jkl.txt"), "").unwrap();
        cx.simulate_keystrokes("secondary-f j k l space j");
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse("space").unwrap(),
        });
        cx.run_until_parked();
        assert_eq!(players(&view, cx), (0, 0));
        assert!(!is_playing(&view, cx));
        cx.simulate_keystrokes("escape l");
        assert_eq!(players(&view, cx), (1, 0), "outside of it, they work");
    }

    #[gpui::test]
    fn the_bar_scrubs_and_never_moves_the_object(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-1080p30.mp4"], cx);
        let state = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let bounds = view.workspace.scene().objects()[0].bounds;
                (bounds, view.canvas.selection().clone())
            })
        };
        let before = state(cx);
        let start = on_track(&view, 0.25, cx);
        drag(cx, MouseButton::Left, start, (100., -300.));
        view.read_with(cx, |view, _| {
            assert!(view.playback.session.is_scrubbing() && view.canvas.is_idle());
        });
        // Far outside of the bar, and of the window.
        let far = point(px(5_000.), px(-50.));
        cx.simulate_mouse_move(far, MouseButton::Left, NONE);
        cx.simulate_mouse_up(far, MouseButton::Left, NONE);
        until(&view, cx, "the last frame", |view| {
            view.playback.has_ended()
        });
        assert_eq!(state(cx), before);
        assert!(!is_playing(&view, cx), "it was not playing before");

        // The frame at the middle, and no other after it.
        let (start, middle) = (on_track(&view, 0.0, cx), on_track(&view, 0.5, cx));
        cx.simulate_mouse_down(start, MouseButton::Left, NONE);
        cx.simulate_mouse_move(middle, MouseButton::Left, NONE);
        cx.simulate_mouse_up(middle, MouseButton::Left, NONE);
        let (target, length) = view.read_with(cx, |view, _| {
            let Some((_, Length::Known(length))) = view.playback.length else {
                panic!("a length")
            };
            (length / 2, length)
        });
        let settled = |view: &WorkspaceView| !view.playback.player.as_ref().unwrap().is_waiting();
        until(&view, cx, "the middle", settled);
        let at = view.read_with(cx, |view, _| shown(view)).unwrap();
        let error = target.as_millis().abs_diff(at);
        assert!(error <= 34, "{at} ms instead of {target:?} of {length:?}");

        // Escape goes back, keeps the selection, and its repeats do nothing.
        let end = on_track(&view, 0.9, cx);
        cx.simulate_mouse_down(end, MouseButton::Left, NONE);
        frame(cx);
        cx.simulate_keystrokes("escape escape");
        until(&view, cx, "the frame from before", settled);
        assert_eq!(view.read_with(cx, |view, _| shown(view)), Some(at));
        assert_eq!(state(cx), before);
        cx.simulate_mouse_up(end, MouseButton::Left, NONE);

        // Losing the focus ends a drag where it is.
        cx.simulate_mouse_down(start, MouseButton::Left, NONE);
        cx.deactivate_window();
        view.read_with(cx, |view, _| assert!(!view.playback.session.is_scrubbing()));
        until(&view, cx, "the first frame", |view| shown(view) == Some(0));

        // The button plays, and the rest of the bar does nothing.
        let button = view.read_with(cx, |view, _| {
            let button = view.controls().unwrap().1.button;
            point(
                px(button.origin.x as f32 + 9.),
                px(button.origin.y as f32 + 49.),
            )
        });
        cx.simulate_click(button, NONE);
        assert!(is_playing(&view, cx));
        cx.simulate_click(button, NONE);
        assert!(!is_playing(&view, cx));
        let time = on_track(&view, 1.1, cx);
        drag(cx, MouseButton::Left, time, (50., 50.));
        cx.simulate_mouse_up(time, MouseButton::Left, NONE);
        assert_eq!(state(cx), before);
        assert_eq!(players(&view, cx), (1, 0));
    }

    #[gpui::test]
    fn a_file_that_changes_or_goes_away_stops_with_a_reason(cx: &mut TestAppContext) {
        let (fixture, view, cx) = opened(&["count-h264-1080p30.mp4"], cx);
        let path = fixture.0.join("0 count-h264-1080p30.mp4");
        paused(&view, cx);
        fs::copy(clip("h264.mp4"), &path).unwrap();
        cx.simulate_keystrokes("l");
        until(&view, cx, "the change", |view| {
            view.playback.session.subject().is_none()
        });
        assert_eq!(remark(&view, cx), Some("changed on disk"));
        assert_eq!(players(&view, cx).0, 0);

        // Playing again takes the new file.
        until(&view, cx, "its poster", |view| {
            view.previews.is_settled() && view.subject().is_some()
        });
        reaped(&view, cx);
        paused(&view, cx);
        assert_eq!(remark(&view, cx), None);

        // Another app wrote to it while this one was in the background.
        fs::copy(clip("h264.mov"), &path).unwrap();
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        until(&view, cx, "the change", |view| {
            view.playback.session.subject().is_none()
        });
        assert_eq!(remark(&view, cx), Some("changed on disk"));

        until(&view, cx, "its poster", |view| {
            view.previews.is_settled() && view.subject().is_some()
        });
        reaped(&view, cx);
        paused(&view, cx);
        fs::remove_file(&path).unwrap();
        cx.simulate_keystrokes("l");
        until(&view, cx, "the end", |view| {
            view.playback.session.subject().is_none()
        });
        assert_eq!(remark(&view, cx), Some("unavailable"));
    }

    #[gpui::test]
    fn a_damaged_or_unsupported_video_never_disturbs_browsing(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["h264.mp4", "vp9.mkv"], cx);
        // Without a poster there is nothing to play.
        select(&view, 1, cx);
        enlarge(&view, cx);
        until(&view, cx, "its failure", |view| view.previews.is_settled());
        view.read_with(cx, |view, _| {
            assert!(
                view.remark(view.workspace.scene().objects()[1].id)
                    .is_some()
            );
            assert!(view.subject().is_none() && !view.has_controls());
        });
        cx.simulate_keystrokes("k");
        assert_eq!(players(&view, cx), (0, 0));
    }

    #[gpui::test]
    fn damage_behind_the_poster_leads_back_to_it(cx: &mut TestAppContext) {
        let fixture = Fixture::new(0);
        let whole = fs::read(clip("count-h264-1080p30.mp4")).unwrap();
        // The index is in front, so the beginning still plays.
        let half = &whole[..whole.len() / 2];
        fs::write(fixture.0.join("half.mp4"), half).unwrap();
        let (view, cx) = shown_folder(&fixture, cx);
        cx.simulate_keystrokes("k");
        assert_eq!(players(&view, cx), (1, 0));
        until(&view, cx, "a frame", |view| shown(view).is_some());
        until(&view, cx, "the damage", |view| {
            view.playback.session.subject().is_none()
        });
        assert_eq!(remark(&view, cx), Some("damaged"));
        assert!(view.read_with(cx, |view, _| view.subject().is_some()));
        assert_eq!(players(&view, cx).0, 0);
    }

    #[gpui::test]
    fn hdr_is_named_and_zooming_changes_the_surfaces(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["pq.mp4", "count-h264-4k60.mp4"], cx);
        paused(&view, cx);
        assert_eq!(remark(&view, cx), Some("HDR shown as SDR"));

        select(&view, 1, cx);
        enlarge(&view, cx);
        until(&view, cx, "a poster", |view| view.previews.is_settled());
        paused(&view, cx);
        let size = |view: &WorkspaceView| {
            view.playback
                .player
                .as_ref()?
                .shown()
                .map(|shown| shown.size())
        };
        let large = view.read_with(cx, |view, _| size(view)).unwrap();
        view.update(cx, |view, cx| {
            view.canvas.zoom_by(view.workspace.scene_mut(), 0.1);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| size(view)), Some(large));
        cx.executor().advance_clock(SETTLED);
        until(&view, cx, "smaller surfaces", |view| {
            size(view) == Some((480, 270))
        });
        assert_eq!(players(&view, cx).0, 1, "the file stays open");
        let text = view.read_with(cx, |view, _| view.video_diagnostics());
        assert!(text.contains("480 × 270 · 1 of 118 MiB"), "{text}");
    }

    #[gpui::test]
    fn turning_a_video_goes_on_playing_it(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-4k60.mp4"], cx);
        cx.simulate_keystrokes("k");
        until(&view, cx, "a frame", |view| shown(view).is_some());
        let look = |view: &WorkspaceView| {
            let size = view.playback.player.as_ref()?.shown()?.size();
            let object = view.workspace.scene().objects()[0].id;
            Some((size, view.video_size(object)?))
        };
        let is_wide = |(width, height): (u32, u32)| width > height;
        cx.simulate_keystrokes("r");
        // Whichever frame is on screen, it is not distorted.
        let start = Instant::now();
        loop {
            assert_eq!(players(&view, cx), (1, 0), "the file stays open");
            let (size, drawn) = view.read_with(cx, |view, _| look(view)).unwrap();
            assert_eq!(is_wide(size), is_wide(drawn));
            if !is_wide(size) {
                break;
            }
            assert!(start.elapsed().as_secs() < 20, "it is never turned");
            thread::sleep(Duration::from_millis(2));
            frame(cx);
        }
        assert_eq!(remark(&view, cx), None);
        cx.simulate_keystrokes("shift-r");
        until(&view, cx, "a wide frame", |view| {
            look(view).is_some_and(|(size, _)| is_wide(size))
        });
        assert_eq!(players(&view, cx), (1, 0));
    }

    #[test]
    fn a_frame_from_before_a_turn_keeps_its_proportions() {
        assert_eq!(lying_like((1920, 1080), (480, 270)), (1920, 1080));
        assert_eq!(lying_like((1080, 1920), (480, 270)), (1920, 1080));
        assert_eq!(lying_like((600, 600), (480, 480)), (600, 600));
        for media in [(1000, 998), (998, 1000)] {
            for frame in [(480, 480), (480, 482), (482, 480)] {
                assert_eq!(lying_like(media, frame), media);
            }
        }
    }

    #[gpui::test]
    fn turning_back_after_the_file_was_replaced_plays_on(cx: &mut TestAppContext) {
        let (fixture, view, cx) = opened(&["count-h264-1080p30.mp4"], cx);
        let path = fixture.0.join("0 count-h264-1080p30.mp4");
        let settled = |cx: &mut VisualTestContext| {
            until(&view, cx, "its poster", |view| {
                view.previews.is_settled() && view.subject().is_some()
            });
        };
        cx.simulate_keystrokes("r");
        settled(cx);
        // Only the turned one is on screen when the app notices.
        let before = view.read_with(cx, |view, _| view.subject());
        fs::copy(clip("h264.mp4"), &path).unwrap();
        cx.deactivate_window();
        cx.update(|window, _| window.activate_window());
        until(&view, cx, "the new file", |view| view.subject() != before);
        settled(cx);
        paused(&view, cx);
        assert_eq!(remark(&view, cx), None);
        cx.simulate_keystrokes("shift-r");
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(2));
            frame(cx);
        }
        settled(cx);
        assert_eq!(players(&view, cx), (1, 0), "the file did not change again");
        assert_eq!(remark(&view, cx), None);
    }

    #[gpui::test]
    fn a_video_that_the_filter_hides_stops(cx: &mut TestAppContext) {
        let (_fixture, view, cx) = opened(&["count-h264-1080p30.mp4", "h264.mkv"], cx);
        cx.simulate_keystrokes("f shift-f k");
        until(&view, cx, "a frame", |view| shown(view).is_some());
        assert_eq!(players(&view, cx), (1, 0), "it is flagged");
        cx.simulate_keystrokes("f");
        assert_eq!(players(&view, cx).0, 0);
        reaped(&view, cx);
        cx.simulate_keystrokes("k shift-f");
        assert_eq!(players(&view, cx), (0, 0));
    }

    #[test]
    fn the_bar_stays_on_screen_and_needs_room() {
        let viewport = Size {
            width: 1000.0,
            height: 700.0,
        };
        let bar = |x, y, width, height| {
            Controls::new(Rect::new(x, y, width, height), viewport).map(|it| it.bar)
        };
        assert_eq!(bar(0., 0., 150., 300.), None);
        // An object at 100%.
        assert_eq!(bar(0., 0., 160., 90.), Some(Rect::new(8., 54., 144., 28.)));
        assert_eq!(bar(0., 0., 400., 60.), None);
        assert_eq!(bar(900., 0., 400., 300.), None, "the visible part is small");
        let small = bar(100., 100., 300., 200.).unwrap();
        assert_eq!(small, Rect::new(108., 264., 284., 28.));
        // Larger than the window: centered at its bottom.
        let large = bar(-5_000., -5_000., 9_000., 9_000.).unwrap();
        assert_eq!(large, Rect::new(180., 664., 640., 28.));
        assert_eq!(clock_text(Duration::from_millis(59_999)), "0:59");
        assert_eq!(clock_text(Duration::from_secs(3_725)), "1:02:05");
    }
}
