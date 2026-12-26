//! Finding files by name. The bar appears in the toolbar and takes the typed
//! text while it is open.
//!
//! Text arrives as key presses, so input methods that compose characters, such
//! as those for Japanese, do not work here yet.

use gpui::{
    AnyElement, Context, FocusHandle, KeyDownEvent, SharedString, Task, Window, div, prelude::*, px,
};
use visual_manager_core::{identity::Locator, scene::ObjectId};

use crate::{
    desktop::{EraseLetter, FindFile, FindNext, FindPrevious, StopFinding},
    theme::Theme,
    view::WorkspaceView,
};

/// Key bindings with this context work only while the bar has the focus.
pub const CONTEXT: &str = "Find";

pub struct Find {
    text: String,
    /// In order of appearance on the canvas, which is that of their IDs.
    matches: Vec<ObjectId>,
    /// Which of them is selected.
    current: usize,
    focus: FocusHandle,
    /// Replaced, and thereby cancelled, with every letter.
    searching: Option<Task<()>>,
}

impl Find {
    /// Starts over, because the files are others now.
    pub fn reset(&mut self) {
        self.text.clear();
        self.matches.clear();
        self.searching = None;
    }
}

/// Compares names without regard to case, and nothing else.
fn search(text: &str, files: &[(ObjectId, Locator)]) -> Vec<ObjectId> {
    let text = text.to_lowercase();
    let matches = |(_, locator): &&(ObjectId, Locator)| {
        !text.is_empty() && locator.display_name().to_lowercase().contains(&text)
    };
    files.iter().filter(matches).map(|(id, _)| *id).collect()
}

impl WorkspaceView {
    pub fn find(&mut self, _: &FindFile, window: &mut Window, cx: &mut Context<Self>) {
        let find = self.finding.get_or_insert_with(|| Find {
            text: String::new(),
            matches: Vec::new(),
            current: 0,
            focus: cx.focus_handle(),
            searching: None,
        });
        find.focus.focus(window, cx);
        cx.notify();
    }

    pub fn stop_finding(&mut self, _: &StopFinding, window: &mut Window, cx: &mut Context<Self>) {
        self.finding = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn type_letter(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        // The canvas would take the space bar for its own.
        cx.stop_propagation();
        let modifiers = event.keystroke.modifiers;
        let typed = event.keystroke.key_char.as_deref();
        let typed = typed.filter(|text| !text.contains(char::is_control));
        if let (Some(find), Some(typed)) = (&mut self.finding, typed)
            && !modifiers.platform
            && !modifiers.control
        {
            find.text.push_str(typed);
            self.search(cx);
        }
    }

    fn erase_letter(&mut self, _: &EraseLetter, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.finding {
            find.text.pop();
            self.search(cx);
        }
    }

    /// Finds the matches again among the objects that are shown now, without going
    /// to one of them.
    pub fn search_again(&mut self, cx: &mut Context<Self>) {
        self.search_and(false, cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        self.search_and(true, cx);
    }

    fn search_and(&mut self, go: bool, cx: &mut Context<Self>) {
        let objects = self.workspace.scene().shown();
        let file = |id| Some((id, self.workspace.locator(id)?.clone()));
        let files: Vec<_> = objects.filter_map(|object| file(object.id)).collect();
        let Some(find) = &mut self.finding else {
            return;
        };
        let text = find.text.clone();
        let executor = cx.background_executor();
        let work = executor.spawn(async move { search(&text, &files) });
        find.searching = Some(cx.spawn(async move |view, cx| {
            let matches = work.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(find) = &mut view.finding {
                    find.matches = matches;
                    find.current = 0;
                    match go {
                        true => view.show_match(cx),
                        false => cx.notify(),
                    }
                }
            });
        }));
        cx.notify();
    }

    fn step_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(find) = &mut self.finding
            && !find.matches.is_empty()
        {
            let count = find.matches.len();
            find.current = (find.current + if forward { 1 } else { count - 1 }) % count;
            self.show_match(cx);
        }
    }

    fn show_match(&mut self, cx: &mut Context<Self>) {
        self.release();
        if let Some(find) = &self.finding
            && let Some(&id) = find.matches.get(find.current)
            // It may have been removed or hidden since.
            && self.workspace.scene().is_shown(id)
        {
            self.canvas.select([id].into_iter().collect());
            self.canvas.show_selection(self.workspace.scene_mut());
        }
        cx.notify();
    }

    pub fn find_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let find = self.finding.as_ref()?;
        let (text, color): (SharedString, _) = match find.text.is_empty() {
            true => ("Find by name".into(), theme.muted),
            false => (format!("{}▏", find.text).into(), theme.text),
        };
        let count = match (find.text.is_empty(), find.matches.len()) {
            (true, _) => String::new(),
            (false, 0) => "None".into(),
            (false, count) => format!("{} of {count}", find.current + 1),
        };
        let bar = div()
            .track_focus(&find.focus)
            .key_context(CONTEXT)
            .on_key_down(cx.listener(Self::type_letter))
            .on_action(cx.listener(Self::erase_letter))
            .on_action(cx.listener(Self::stop_finding))
            .on_action(cx.listener(|view, _: &FindNext, _, cx| view.step_match(true, cx)))
            .on_action(cx.listener(|view, _: &FindPrevious, _, cx| view.step_match(false, cx)))
            .w(px(260.0))
            .flex()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(theme.accent)
            .bg(theme.canvas)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(color)
                    .child(text),
            )
            .child(div().text_color(theme.muted).child(count));
        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        desktop::key_bindings,
        view::tests::{Fixture, finish, open_view},
    };
    use gpui::TestAppContext;
    use std::fs;

    #[gpui::test]
    fn typing_a_name_selects_and_shows_the_file(cx: &mut TestAppContext) {
        cx.update(|cx| cx.bind_keys(key_bindings()));
        let fixture = Fixture::new(500);
        fs::write(fixture.0.join("zz Harbor at Dawn.jpg"), "").unwrap();
        fs::write(fixture.0.join("zz harbor.txt"), "").unwrap();
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        cx.update(|window, _| window.activate_window());
        finish(&view, cx);
        let selected = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |view, _| {
                let &[id] = view.canvas.selection().ids() else {
                    return None;
                };
                let bounds = view.workspace.scene().get(id)?.bounds;
                let screen = view.canvas.camera().project(bounds);
                assert!(screen.origin.x >= 0. && screen.origin.y >= 0.);
                assert!(screen.right() <= view.canvas.viewport().width);
                assert!(screen.bottom() <= view.canvas.viewport().height);
                Some(view.locator(id)?.display_name().into_owned())
            })
        };

        cx.simulate_keystrokes("secondary-f h a r b o r x backspace");
        cx.run_until_parked();
        assert_eq!(selected(cx).unwrap(), "zz Harbor at Dawn.jpg");
        cx.simulate_keystrokes("enter");
        assert_eq!(selected(cx).unwrap(), "zz harbor.txt");
        cx.simulate_keystrokes("enter");
        assert_eq!(selected(cx).unwrap(), "zz Harbor at Dawn.jpg");
        cx.simulate_keystrokes("shift-enter");
        assert_eq!(selected(cx).unwrap(), "zz harbor.txt");
        // Erasing text must not remove objects, and spaces must not pan.
        cx.simulate_keystrokes("backspace space");
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.workspace.scene().objects().len(), 502);
            assert!(!view.space_held);
        });
        cx.simulate_keystrokes("escape");
        view.read_with(cx, |view, _| assert!(view.finding.is_none()));
        assert!(selected(cx).is_some(), "closing keeps the selection");
        cx.simulate_keystrokes("backspace");
        view.read_with(cx, |view, _| {
            assert_eq!(view.workspace.scene().objects().len(), 501);
        });
    }
}
