//! Stands in for `playback.rs` where GPUI cannot draw the surfaces of a video.
//! Videos have no picture there either, so none can be selected to play.

use gpui::{App, Bounds, Context, InteractiveElement, Pixels, Window};
use visual_manager_core::{geometry::Point, scene::ObjectId};

use crate::view::WorkspaceView;

pub struct Playback;

impl Playback {
    pub fn new(_: &mut Window, _: &mut Context<WorkspaceView>) -> Self {
        Self
    }

    pub fn stop(&mut self) {}

    pub fn shows(&self, _: ObjectId) -> bool {
        false
    }
}

impl WorkspaceView {
    pub fn follow_video(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    pub fn video_commands<E: InteractiveElement>(&self, div: E, _: &mut Context<Self>) -> E {
        div
    }

    pub fn space_down(&mut self, _: &mut Context<Self>) {}

    pub fn space_up(&mut self, _: &mut Context<Self>) {}

    pub fn spoil_tap(&mut self) {}

    pub fn press_video(&mut self, _: Point, _: &mut Context<Self>) -> bool {
        false
    }

    pub fn drag_video(&mut self, _: Point, _: bool) -> bool {
        false
    }

    pub fn release_video(&mut self) -> bool {
        false
    }

    pub fn cancel_video(&mut self) -> bool {
        false
    }

    pub fn video_size(&self, _: ObjectId) -> Option<(u32, u32)> {
        None
    }

    pub fn video_remark(&self, _: ObjectId) -> Option<&'static str> {
        None
    }

    pub fn video_diagnostics(&self) -> String {
        "no playback".into()
    }

    pub fn has_controls(&self) -> bool {
        false
    }

    pub fn paint_video(&self, _: ObjectId, _: Bounds<Pixels>, _: &mut Window) -> bool {
        false
    }

    pub fn flush_video(&mut self, _: gpui::Point<Pixels>, _: &mut Window) {}

    pub fn paint_controls(&self, _: gpui::Point<Pixels>, _: &mut Window, _: &mut App) {}
}
