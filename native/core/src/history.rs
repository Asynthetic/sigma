//! What can be undone.
//!
//! Each entry is one action of the user. A continuous drag is a single entry,
//! and one that Escape cancelled never becomes one. Entries hold the values
//! before and after instead of a difference, so undoing is exact.

use std::collections::VecDeque;

use crate::{
    geometry::{Rect, Turn},
    identity::AssetId,
    scene::{Object, ObjectId},
    workspace::Placed,
};

/// Most memory that all entries may take together. Moving 100,000 objects at
/// once takes about 7 MiB.
const MAX_BYTES: usize = 64 << 20;
const MAX_ENTRIES: usize = 1_000;

#[derive(Debug)]
pub enum Change {
    Arrange {
        /// Bounds before and after, in order of ID.
        bounds: Vec<(ObjectId, Rect, Rect)>,
        /// Objects raised above the others before and after.
        raised: Option<(Vec<ObjectId>, Vec<ObjectId>)>,
        /// Objects whose size the user determined with this change.
        settled: Vec<ObjectId>,
        /// How far objects were turned before and after, in order of ID. Their
        /// bounds are listed as well.
        turns: Vec<(ObjectId, Turn, Turn)>,
    },
    /// Objects that were added, or removed. `absent` holds them while they are
    /// not in the scene.
    Presence {
        adds: bool,
        ids: Vec<ObjectId>,
        absent: Vec<Object<Placed>>,
        /// Paint order while the objects exist.
        raised: Vec<ObjectId>,
    },
    /// Assets that were flagged, or whose flag was removed. Only those for which
    /// that changed something.
    Flag { assets: Vec<AssetId>, flagged: bool },
}

impl Change {
    fn bytes(&self) -> usize {
        match self {
            Self::Arrange {
                bounds,
                raised,
                settled,
                turns,
            } => {
                let order = raised.as_ref().map_or(0, |(a, b)| a.len() + b.len());
                size_of_val(bounds.as_slice())
                    + size_of_val(turns.as_slice())
                    + (order + settled.len()) * size_of::<ObjectId>()
            }
            // Whichever way it is applied, all of the objects may be absent.
            Self::Presence { ids, raised, .. } => {
                ids.len() * size_of::<Object<Placed>>()
                    + (ids.len() + raised.len()) * size_of::<ObjectId>()
            }
            Self::Flag { assets, .. } => size_of_val(assets.as_slice()),
        }
    }
}

#[derive(Debug)]
struct Entry {
    change: Change,
    /// [`State::step`] before and after.
    steps: (u64, u64),
}

/// Names the contents of a workspace. Equal names mean equal contents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Changes so far that cannot be undone.
    permanent: u64,
    /// Undoing returns to the step from before.
    step: u64,
}

#[derive(Debug, Default)]
pub struct History {
    done: VecDeque<Entry>,
    undone: Vec<Entry>,
    bytes: usize,
    state: State,
    last_step: u64,
}

impl History {
    pub fn state(&self) -> State {
        self.state
    }

    /// Records a change that has already been made. What was undone before
    /// cannot be redone any more.
    pub fn record(&mut self, change: Change) {
        for entry in self.undone.drain(..) {
            self.bytes -= entry.change.bytes();
        }
        let before = self.state.step;
        self.last_step += 1;
        self.state.step = self.last_step;
        self.bytes += change.bytes();
        self.done.push_back(Entry {
            change,
            steps: (before, self.state.step),
        });
        // The latest entry stays even if it exceeds the limit on its own.
        while self.done.len() > 1 && (self.bytes > MAX_BYTES || self.done.len() > MAX_ENTRIES) {
            let oldest = self.done.pop_front().expect("more than one");
            self.bytes -= oldest.change.bytes();
        }
    }

    /// Notes a change that cannot be undone. No earlier state returns any more,
    /// because undoing other changes does not take this one back.
    pub fn record_permanent(&mut self) {
        self.state.permanent += 1;
    }

    pub fn can_undo(&self) -> bool {
        !self.done.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.undone.is_empty()
    }

    /// Takes the latest change back with `revert`.
    pub fn undo(&mut self, revert: impl FnOnce(&mut Change)) -> bool {
        let Some(mut entry) = self.done.pop_back() else {
            return false;
        };
        revert(&mut entry.change);
        self.state.step = entry.steps.0;
        self.undone.push(entry);
        true
    }

    /// Makes the change again that was undone last.
    pub fn redo(&mut self, apply: impl FnOnce(&mut Change)) -> bool {
        let Some(mut entry) = self.undone.pop() else {
            return false;
        };
        apply(&mut entry.change);
        self.state.step = entry.steps.1;
        self.done.push_back(entry);
        true
    }

    /// Adjusts an object in the entries up to the one where the user determined
    /// its size, once the proportions of its media are known. Otherwise, undoing
    /// a move from before would bring the square back. `aspect` is that of the
    /// media as its file has it, and `turn` how far the object is turned now.
    pub fn refit(&mut self, id: ObjectId, aspect: f64, turn: Turn) {
        let mut chosen = false;
        let turns = |change: &Change| match change {
            Change::Arrange { turns, .. } => {
                let index = turns.binary_search_by_key(&id, |entry| entry.0).ok()?;
                Some((turns[index].1, turns[index].2))
            }
            _ => None,
        };
        // Each entry needs the turn that the object had back then.
        let mut entries = self.done.iter().chain(self.undone.iter().rev());
        let first = entries.find_map(|entry| turns(&entry.change));
        let mut turn = first.map_or(turn, |(before, _)| before);
        let fit = |bounds: Rect, turn: Turn| {
            let (width, height) = turn.sides((aspect, 1.0));
            bounds.fit_aspect(width / height)
        };
        // In the order in which they were made.
        for entry in self.done.iter_mut().chain(self.undone.iter_mut().rev()) {
            let bytes = entry.change.bytes();
            let (earlier, later) = turns(&entry.change).unwrap_or((turn, turn));
            turn = later;
            match &mut entry.change {
                Change::Arrange { .. } if chosen => {}
                Change::Arrange {
                    bounds, settled, ..
                } => {
                    if let Some(index) = settled.iter().position(|settled| *settled == id) {
                        chosen = true;
                        // Undoing this now leads to a size that is final, too.
                        settled.remove(index);
                    }
                    if let Ok(index) = bounds.binary_search_by_key(&id, |entry| entry.0) {
                        let (_, before, after) = &mut bounds[index];
                        *before = fit(*before, earlier);
                        if !chosen {
                            *after = fit(*after, later);
                        }
                    }
                }
                Change::Presence { absent, .. } => {
                    if let Ok(index) = absent.binary_search_by_key(&id, |object| object.id) {
                        let object = &mut absent[index];
                        if !std::mem::replace(&mut object.payload.settled, true) {
                            object.bounds = fit(object.bounds, object.payload.turn);
                        }
                    }
                }
                Change::Flag { .. } => {}
            }
            self.bytes -= bytes - entry.change.bytes();
        }
    }

    /// Objects that exist only in the history.
    pub fn absent(&self) -> impl Iterator<Item = &Object<Placed>> {
        let entries = self.done.iter().chain(&self.undone);
        entries.flat_map(|entry| match &entry.change {
            Change::Presence { absent, .. } => absent.as_slice(),
            Change::Arrange { .. } | Change::Flag { .. } => &[],
        })
    }
}
