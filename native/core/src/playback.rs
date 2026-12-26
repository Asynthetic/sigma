//! What should happen to the one video that can play, without any decoder.
//!
//! ```text
//!          play, step or scrub          admitted
//!   Poster ───────────────────▶ Wanted ─────────▶ Open: playing, paused
//!     ▲                            │                │      or scrubbing
//!     └──── another selection, removed, changed, ───┘
//!           failed, or out of sight for too long
//! ```
//!
//! A [`Session`] holds what the user wants. Whoever owns the player asks
//! [`Session::next`] what to do about it, does that, and asks again until there is
//! nothing left. So every way to stop, seek or pause is one change here, and the
//! order in which the player learns about them is decided in one place.
//!
//! - **One player at a time.** A closing one counts until its thread has ended,
//!   because it holds its memory until then. One more may open meanwhile, and a
//!   third waits.
//! - **One target at a time.** While a seek is under way, only the latest of the
//!   following ones is kept. Otherwise a drag along the track would restart the
//!   decoder faster than it can show a frame. Letting go does not wait.
//! - **Out of sight** a video pauses at once and gives up its player after
//!   [`PARK`]. It remembers where it was.

use std::time::{Duration, Instant};

use crate::{
    identity::{AssetId, Fingerprint},
    scene::ObjectId,
};

/// How long a video that cannot be seen keeps its player.
pub const PARK: Duration = Duration::from_secs(10);
/// How far one step back or forward goes.
pub const STEP: Duration = Duration::from_secs(5);
/// Players that may be closing while another one opens.
const MAX_CLOSING: usize = 1;

/// A press of the space bar that is shorter than this plays or pauses.
const TAP: Duration = Duration::from_millis(400);

/// Longest sides of surfaces. Each has four times the pixels of the one before.
const SIDES: [u32; 4] = [480, 960, 1920, 3840];
/// Most pixels of a surface, whatever its shape: those of a 4K frame.
pub const MAX_SURFACE_PIXELS: u64 = 3840 * 2160;

/// What a player belongs to. With any other of these, it is of no use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Subject {
    pub object: ObjectId,
    pub asset: AssetId,
    pub fingerprint: Fingerprint,
}

/// What to do with the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    /// Open the file of this subject, paused.
    Open(Subject),
    /// Let go of the player. Call [`Session::closed`] when its thread has ended.
    Close,
    Seek(Duration),
    Play,
    Pause,
}

/// What the player is doing, as far as that decides what is next.
#[derive(Clone, Copy, Debug, Default)]
pub struct Observed {
    pub length: Length,
    /// The frame of the last seek is not there yet.
    pub waiting: bool,
}

/// How long the video is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Length {
    /// Nobody has read the file yet.
    #[default]
    Unread,
    /// The file does not say, as in an unfinished recording.
    Unknown,
    Known(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Place {
    At(Duration),
    /// From 0 to 1. The track can be dragged before the length is known.
    Part(f64),
}

impl Place {
    fn resolve(self, length: Length) -> Option<Duration> {
        match (self, length) {
            (Self::At(at), Length::Known(length)) => Some(at.min(length)),
            (Self::At(at), _) => Some(at),
            (Self::Part(part), Length::Known(length)) => Some(length.mul_f64(part)),
            (Self::Part(_), _) => None,
        }
    }
}

/// Whether the subject of a session is still there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Followed {
    Kept,
    /// Something else is selected, or the object is gone.
    Left,
    /// The same object shows a file with other contents.
    Changed,
}

#[derive(Debug, Default)]
pub struct Session {
    subject: Option<Subject>,
    /// Whose player is open.
    open: Option<Subject>,
    /// Players that were let go but have not ended.
    closing: usize,
    /// What the user wants. A drag along the track interrupts it.
    playing: bool,
    /// What the player was told last.
    running: bool,
    /// Where to go once the seek before has arrived.
    target: Option<Place>,
    /// Do not wait for that.
    urgent: bool,
    /// During a drag along the track, where it began. `None` inside means from the
    /// poster.
    scrub: Option<Option<Duration>>,
    hidden: Option<Instant>,
    /// Where a video was when it lost its player out of sight.
    parked: Option<(Subject, Duration)>,
}

impl Session {
    pub fn subject(&self) -> Option<Subject> {
        self.subject
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn is_scrubbing(&self) -> bool {
        self.scrub.is_some()
    }

    /// Players that hold memory: the open one, and those that are closing.
    pub fn players(&self) -> (usize, usize) {
        (usize::from(self.open.is_some()), self.closing)
    }

    /// Whether a player is wanted but has to wait for others to end.
    pub fn is_held_up(&self) -> bool {
        self.subject.is_some() && self.open.is_none()
    }

    /// Keeps going only if `selected` is what this session is about. Costs nothing
    /// when it is, so it can be asked before every frame.
    pub fn follow(&mut self, selected: Option<Subject>) -> Followed {
        if self
            .parked
            .is_some_and(|(parked, _)| selected != Some(parked))
        {
            self.parked = None;
        }
        let Some(subject) = self.subject else {
            return Followed::Kept;
        };
        if selected == Some(subject) {
            return Followed::Kept;
        }
        self.stop();
        let same = |other: Subject| (other.object, other.asset) == (subject.object, subject.asset);
        match selected.is_some_and(same) {
            true => Followed::Changed,
            false => Followed::Left,
        }
    }

    /// Makes `subject` the one that may have a player.
    fn begin(&mut self, subject: Subject) {
        if self.subject == Some(subject) {
            return;
        }
        let parked = self.parked.take().filter(|(parked, _)| *parked == subject);
        self.stop();
        self.subject = Some(subject);
        self.target = parked.map(|(_, at)| Place::At(at));
    }

    /// Plays from where the video is, or from the beginning if it has `ended`.
    pub fn play(&mut self, subject: Subject, ended: bool) {
        self.begin(subject);
        self.playing = true;
        if ended && self.target.is_none() {
            self.target = Some(Place::At(Duration::ZERO));
        }
    }

    /// The user pauses, or the last frame was shown.
    pub fn pause(&mut self) {
        self.playing = false;
    }

    /// Moves by [`STEP`]. `clock` is the time of the player, if there is one.
    pub fn step(&mut self, subject: Subject, forward: bool, clock: Duration, length: Length) {
        self.begin(subject);
        let from = self.position(subject, clock, length);
        self.target = Some(Place::At(match forward {
            true => from + STEP,
            false => from.saturating_sub(STEP),
        }));
    }

    /// The track was pressed at a part of its length, from 0 to 1.
    pub fn grab(&mut self, subject: Subject, part: f64, clock: Duration, length: Length) {
        let had_player = self.open == Some(subject);
        self.begin(subject);
        // Without a player, only one that was out of sight has a place to go back to.
        let has_place = had_player || self.target.is_some();
        let before = has_place.then(|| self.position(subject, clock, length));
        self.scrub = Some(before);
        self.drag(part);
    }

    /// Follows the pointer, wherever it is.
    pub fn drag(&mut self, part: f64) {
        if self.scrub.is_some() && part.is_finite() {
            self.target = Some(Place::Part(part.clamp(0.0, 1.0)));
        }
    }

    /// Stays where the drag has led, without waiting for frames on the way.
    pub fn let_go(&mut self) {
        if self.scrub.take().is_some() {
            self.urgent = self.target.is_some();
        }
    }

    /// Goes back to where the drag began. Returns whether there was one.
    pub fn cancel(&mut self) -> bool {
        match self.scrub.take() {
            None => return false,
            // There was only the poster.
            Some(None) => self.stop(),
            Some(Some(before)) => {
                self.target = Some(Place::At(before));
                self.urgent = true;
            }
        }
        true
    }

    /// Back to the poster. The player is closed with the next order.
    pub fn stop(&mut self) {
        *self = Self {
            open: self.open,
            running: self.running,
            closing: self.closing,
            ..Self::default()
        };
    }

    /// Whether the video is on screen. `clock` is the time to come back to, which is
    /// the beginning after the last frame.
    pub fn look(&mut self, visible: bool, clock: Duration, now: Instant) {
        let Some(subject) = self.subject.filter(|_| !visible) else {
            self.hidden = None;
            return;
        };
        self.let_go();
        self.pause();
        let since = *self.hidden.get_or_insert(now);
        if now.saturating_duration_since(since) >= PARK {
            let at = self.position(subject, clock, Length::Unread);
            self.stop();
            self.parked = Some((subject, at));
        }
    }

    /// When to look again at a video that is out of sight.
    pub fn parks_at(&self) -> Option<Instant> {
        self.hidden.map(|since| since + PARK)
    }

    /// The thread of a player that was let go has ended.
    pub fn closed(&mut self) {
        self.closing = self.closing.saturating_sub(1);
    }

    /// The time to show for `subject`, which is where it is going if it is.
    pub fn position(&self, subject: Subject, clock: Duration, length: Length) -> Duration {
        let parked = self.parked.filter(|(parked, _)| *parked == subject);
        let at = match (self.subject == Some(subject), self.target) {
            (true, Some(target)) => target.resolve(length).unwrap_or(clock),
            (true, None) => clock,
            (false, _) => parked.map_or(Duration::ZERO, |(_, at)| at),
        };
        match length {
            Length::Known(length) => at.min(length),
            _ => at,
        }
    }

    /// The part of the track in front of the playhead.
    pub fn part(&self, subject: Subject, clock: Duration, length: Length) -> f64 {
        if self.subject == Some(subject)
            && let Some(Place::Part(part)) = self.target
        {
            return part;
        }
        match length {
            Length::Known(whole) if !whole.is_zero() => {
                self.position(subject, clock, length).as_secs_f64() / whole.as_secs_f64()
            }
            _ => 0.0,
        }
    }

    /// What to do next, or `None` when the player does what is wanted. Expects the
    /// order to be carried out before the next call.
    pub fn next(&mut self, player: Observed) -> Option<Order> {
        if self.open.is_some() && self.open != self.subject {
            self.open = None;
            self.closing += 1;
            return Some(Order::Close);
        }
        let subject = self.subject?;
        if self.open.is_none() {
            if self.closing > MAX_CLOSING {
                return None;
            }
            self.open = Some(subject);
            self.running = false;
            // The first frame is not what was asked for.
            self.urgent = self.target.is_some();
            return Some(Order::Open(subject));
        }
        if let Some(target) = self.target {
            match target.resolve(player.length) {
                Some(at) if self.urgent || !player.waiting => {
                    self.target = None;
                    self.urgent = false;
                    return Some(Order::Seek(at));
                }
                // It will never be known how much a part is.
                None if player.length == Length::Unknown => self.target = None,
                _ => {}
            }
        }
        let run = self.playing && self.scrub.is_none();
        (run != std::mem::replace(&mut self.running, run)).then_some(match run {
            true => Order::Play,
            false => Order::Pause,
        })
    }
}

/// Tells a tap of the space bar, which plays and pauses, from holding it, which
/// turns dragging into panning.
#[derive(Debug, Default)]
pub struct Tap(Option<Instant>);

impl Tap {
    pub fn down(&mut self, now: Instant) {
        self.0 = Some(now);
    }

    /// The pointer was pressed, or the key means something else now.
    pub fn spoil(&mut self) {
        self.0 = None;
    }

    /// Whether the key that came up was only tapped.
    pub fn up(&mut self, now: Instant) -> bool {
        let down = self.0.take();
        down.is_some_and(|down| now.saturating_duration_since(down) < TAP)
    }
}

/// The longest side of surfaces for a video of `media` pixels whose longest side
/// takes `needed` physical pixels on screen.
///
/// `before` is what the player uses now. It is only given up for a smaller one
/// when a quarter of that is to spare, so zooming around a limit changes nothing.
/// The result is never larger than the video.
pub fn surface_side(media: (u32, u32), needed: f64, before: Option<u32>) -> u32 {
    let longest = media.0.max(media.1).max(1);
    let pixels = u64::from(media.0.max(1)) * u64::from(media.1.max(1));
    let shrink = (MAX_SURFACE_PIXELS as f64 / pixels as f64).sqrt().min(1.0);
    let most = ((f64::from(longest) * shrink) as u32).max(1);
    let fitting = |needed: f64| {
        let side = SIDES.into_iter().find(|&side| f64::from(side) >= needed);
        side.unwrap_or(SIDES[SIDES.len() - 1]).min(most)
    };
    let side = fitting(needed);
    match before {
        Some(before) if side < before => fitting(needed * 1.25).min(before),
        _ => side,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        geometry::Rect,
        identity::{Catalog, Locator, Observation, Reconciled},
        scene::Scene,
    };

    const LENGTH: Length = Length::Known(Duration::from_secs(100));

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    /// Different objects that show files of their own.
    fn subjects<const COUNT: usize>() -> [Subject; COUNT] {
        let (mut scene, mut catalog) = (Scene::default(), Catalog::default());
        std::array::from_fn(|index| {
            let seen = Observation {
                locator: Locator::new(format!("/{index}.mov").into()),
                file_key: None,
                revision: None,
            };
            let Reconciled::New { id: asset, .. } = catalog.observe(seen) else {
                panic!("a new file")
            };
            Subject {
                object: scene.insert(Rect::new(0., 0., 1., 1.), ()),
                asset,
                fingerprint: Fingerprint {
                    volume: 1,
                    file: index as u64,
                    size: 1,
                    modified_ns: 0,
                    changed_ns: 0,
                },
            }
        })
    }

    fn orders(session: &mut Session, length: Length, waiting: bool) -> Vec<Order> {
        let player = Observed { length, waiting };
        std::iter::from_fn(|| session.next(player)).collect()
    }

    /// Everything there is to do for a player that has shown its frame.
    fn settled(session: &mut Session) -> Vec<Order> {
        orders(session, LENGTH, false)
    }

    #[test]
    fn a_command_opens_a_player_and_a_selection_does_not() {
        let [one] = subjects();
        let mut session = Session::default();
        assert_eq!(session.follow(Some(one)), Followed::Kept);
        assert_eq!(settled(&mut session), []);
        session.play(one, false);
        assert_eq!(settled(&mut session), [Order::Open(one), Order::Play]);
        session.pause();
        assert_eq!(settled(&mut session), [Order::Pause]);
        assert_eq!(settled(&mut session), []);
        assert_eq!(session.players(), (1, 0));
    }

    #[test]
    fn any_other_selection_lets_go_of_the_player() {
        let [one, two] = subjects();
        for other in [None, Some(two)] {
            let mut session = Session::default();
            session.play(one, false);
            settled(&mut session);
            assert_eq!(session.follow(Some(one)), Followed::Kept);
            assert_eq!(session.follow(other), Followed::Left);
            assert_eq!(settled(&mut session), [Order::Close]);
            assert_eq!(session.subject(), None);
            assert!(!session.is_playing());
        }
    }

    #[test]
    fn a_file_with_other_contents_is_told_from_another_object() {
        let [one, two] = subjects();
        let mut session = Session::default();
        session.play(one, false);
        settled(&mut session);
        let edited = Subject {
            fingerprint: two.fingerprint,
            ..one
        };
        assert_eq!(session.follow(Some(edited)), Followed::Changed);
        assert_eq!(settled(&mut session), [Order::Close]);
    }

    #[test]
    fn a_third_player_waits_until_another_has_ended() {
        let [one, two, three] = subjects();
        let mut session = Session::default();
        session.play(one, false);
        settled(&mut session);
        session.play(two, false);
        let expected = [Order::Close, Order::Open(two), Order::Play];
        assert_eq!(settled(&mut session), expected);
        assert_eq!(session.players(), (1, 1));

        session.play(three, false);
        assert_eq!(settled(&mut session), [Order::Close]);
        assert_eq!(session.players(), (0, 2));
        assert!(session.is_held_up());
        // What is given up while it waits is never opened.
        session.play(two, false);
        session.play(three, false);
        assert_eq!(settled(&mut session), []);
        session.closed();
        assert_eq!(settled(&mut session), [Order::Open(three), Order::Play]);
        session.closed();
        assert_eq!(session.players(), (1, 0));
    }

    #[test]
    fn only_the_latest_of_many_targets_follows_the_one_under_way() {
        let [one] = subjects();
        let mut session = Session::default();
        session.play(one, false);
        settled(&mut session);
        session.grab(one, 0.1, secs(3), LENGTH);
        // The player holds still while the track is dragged.
        let expected = [Order::Seek(secs(10)), Order::Pause];
        assert_eq!(settled(&mut session), expected);
        for part in [0.2, 0.3, 0.4] {
            session.drag(part);
            assert_eq!(orders(&mut session, LENGTH, true), []);
        }
        assert_eq!(session.position(one, secs(10), LENGTH), secs(40));
        assert_eq!(settled(&mut session), [Order::Seek(secs(40))]);
        // Beyond both ends of the track.
        session.drag(-3.0);
        assert_eq!(settled(&mut session), [Order::Seek(secs(0))]);
        session.drag(7.0);
        assert_eq!(orders(&mut session, LENGTH, true), []);
        // Letting go replaces the seek under way and plays on.
        session.let_go();
        let expected = [Order::Seek(secs(100)), Order::Play];
        assert_eq!(orders(&mut session, LENGTH, true), expected);
        session.drag(0.5);
        assert_eq!(settled(&mut session), [], "the drag is over");
    }

    #[test]
    fn a_cancelled_drag_goes_back_to_where_it_began() {
        let [one] = subjects();
        let mut session = Session::default();
        assert!(!session.cancel());
        session.play(one, false);
        settled(&mut session);
        session.grab(one, 0.5, secs(7), LENGTH);
        settled(&mut session);
        session.drag(0.6);
        assert!(session.cancel());
        let expected = [Order::Seek(secs(7)), Order::Play];
        assert_eq!(orders(&mut session, LENGTH, true), expected);
        assert!(!session.cancel());

        // From the poster, back to the poster.
        session.stop();
        settled(&mut session);
        session.grab(one, 0.5, secs(0), Length::Unread);
        settled(&mut session);
        assert!(session.cancel());
        assert_eq!(settled(&mut session), [Order::Close]);
        assert_eq!(session.subject(), None);
    }

    #[test]
    fn a_drag_before_the_length_is_known_is_kept_until_it_is() {
        let [one] = subjects();
        let mut session = Session::default();
        session.grab(one, 0.25, secs(0), Length::Unread);
        assert_eq!(session.part(one, secs(0), Length::Unread), 0.25);
        let opening = orders(&mut session, Length::Unread, true);
        assert_eq!(opening, [Order::Open(one)]);
        // The frame at the start is not waited for.
        let read = orders(&mut session, LENGTH, true);
        assert_eq!(read, [Order::Seek(secs(25))]);

        // Without a length there is no such place.
        session.drag(0.5);
        assert_eq!(orders(&mut session, Length::Unknown, false), []);
        assert_eq!(session.position(one, secs(3), Length::Unknown), secs(3));
    }

    #[test]
    fn steps_add_up_and_stay_inside() {
        let [one] = subjects();
        let mut session = Session::default();
        session.step(one, true, secs(0), Length::Unread);
        assert_eq!(settled(&mut session)[1], Order::Seek(secs(5)));
        // Faster than the frames arrive.
        for _ in 0..3 {
            session.step(one, true, secs(5), LENGTH);
            assert_eq!(orders(&mut session, LENGTH, true), []);
        }
        assert_eq!(settled(&mut session), [Order::Seek(secs(20))]);
        session.step(one, false, secs(3), LENGTH);
        assert_eq!(settled(&mut session), [Order::Seek(secs(0))]);
        session.step(one, true, secs(98), LENGTH);
        assert_eq!(settled(&mut session), [Order::Seek(secs(100))]);
    }

    #[test]
    fn playing_again_after_the_end_starts_over() {
        let [one] = subjects();
        let mut session = Session::default();
        session.play(one, false);
        settled(&mut session);
        session.pause();
        assert_eq!(settled(&mut session), [Order::Pause]);
        session.play(one, true);
        let expected = [Order::Seek(secs(0)), Order::Play];
        assert_eq!(settled(&mut session), expected);
    }

    #[test]
    fn out_of_sight_it_pauses_at_once_and_gives_up_the_player_later() {
        let [one, two] = subjects();
        let mut session = Session::default();
        let start = Instant::now();
        session.play(one, false);
        settled(&mut session);
        session.look(true, secs(4), start);
        assert_eq!((settled(&mut session), session.parks_at()), (vec![], None));
        session.look(false, secs(4), start);
        assert_eq!(settled(&mut session), [Order::Pause]);
        assert_eq!(session.parks_at(), Some(start + PARK));

        // Back in time, it still has its frame but waits for the user.
        session.look(true, secs(4), start + secs(9));
        assert_eq!(settled(&mut session), []);
        session.look(false, secs(4), start + secs(9));
        session.look(false, secs(4), start + secs(18));
        assert_eq!(settled(&mut session), []);
        session.look(false, secs(4), start + secs(19));
        assert_eq!(settled(&mut session), [Order::Close]);

        // It goes on from there, unless something else was selected.
        assert_eq!(session.follow(Some(one)), Followed::Kept);
        assert_eq!(session.position(one, secs(0), LENGTH), secs(4));
        assert_eq!(session.position(two, secs(0), LENGTH), secs(0));
        session.play(one, false);
        let expected = [Order::Open(one), Order::Seek(secs(4)), Order::Play];
        assert_eq!(settled(&mut session), expected);
        session.look(false, secs(8), start);
        session.look(false, secs(8), start + PARK);
        session.follow(Some(two));
        assert_eq!(session.position(one, secs(0), LENGTH), secs(0));
    }

    #[test]
    fn a_short_press_is_a_tap_unless_the_pointer_was_used() {
        let start = Instant::now();
        let mut tap = Tap::default();
        assert!(!tap.up(start), "the key went down elsewhere");
        tap.down(start);
        assert!(tap.up(start + Duration::from_millis(150)));
        tap.down(start);
        assert!(!tap.up(start + TAP));
        tap.down(start);
        tap.spoil();
        assert!(!tap.up(start));
    }

    #[test]
    fn surfaces_follow_the_screen_in_steps() {
        let film = (3840, 2160);
        let sides = [100., 480., 481., 1_900., 2_000., 9_000.];
        let sides = sides.map(|needed| surface_side(film, needed, None));
        assert_eq!(sides, [480, 480, 960, 1920, 3840, 3840]);
        // Growing happens at once, and shrinking only with room to spare.
        assert_eq!(surface_side(film, 961., Some(960)), 1920);
        assert_eq!(surface_side(film, 900., Some(1920)), 1920);
        assert_eq!(surface_side(film, 760., Some(1920)), 960);
        // Never larger than the video.
        assert_eq!(surface_side((640, 360), 5_000., None), 640);
        assert_eq!(surface_side((1080, 1920), 3_000., Some(1920)), 1920);
        // Nor than a 4K frame, whatever the shape.
        for (width, height) in [(7680, 4320), (6000, 6000), (4608, 8192)] {
            let side = surface_side((width, height), 9_000., None);
            let longest = width.max(height);
            let pixels = u64::from(side) * u64::from(side) * u64::from(width.min(height));
            assert!(side <= 3840 && pixels / u64::from(longest) <= MAX_SURFACE_PIXELS);
        }
    }
}
