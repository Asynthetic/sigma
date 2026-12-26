//! Questions on Linux, where no system panel asks them. GPUI has a view for this,
//! but it cuts long text off and ignores the keyboard.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, PromptButton, PromptHandle,
    PromptLevel, PromptResponse, RenderablePromptHandle, Window, div, opaque_grey, prelude::*,
};

use crate::{
    desktop::{CloseWindow, Quit},
    theme::Theme,
};

struct Question {
    text: String,
    detail: Option<String>,
    answers: Vec<PromptButton>,
    focus: FocusHandle,
}

pub fn build(
    _: PromptLevel,
    text: &str,
    detail: Option<&str>,
    answers: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let question = cx.new(|cx| Question {
        text: text.into(),
        detail: detail.map(Into::into),
        answers: answers.to_vec(),
        focus: cx.focus_handle(),
    });
    handle.with_view(question, window, cx)
}

/// Answers that change nothing. Every question with a choice needs one of them.
const HARMLESS: [&str; 4] = ["Cancel", "Not Now", "Keep Waiting", "Only This One"];

/// Enter gives the first answer, and Escape the one that changes nothing.
fn answer(key: &str, answers: &[PromptButton]) -> Option<usize> {
    match (key, answers) {
        ("enter", _) | ("escape", [_]) => Some(0),
        ("escape", _) => answers
            .iter()
            .position(|answer| HARMLESS.contains(&answer.label().as_ref())),
        _ => None,
    }
}

impl Render for Question {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::new(window.appearance());
        let answers = self.answers.iter().enumerate().map(|(index, button)| {
            div()
                .id(index)
                .px_3()
                .py_1()
                .border_1()
                .border_color(if index == 0 {
                    theme.accent
                } else {
                    theme.border
                })
                .rounded_md()
                .cursor_pointer()
                .hover(|style| style.bg(theme.hover))
                .child(button.label().clone())
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(PromptResponse(index));
                    cx.stop_propagation();
                }))
        });
        let panel = div()
            .track_focus(&self.focus)
            // Without the workspace in the focus path, these would end the
            // application at once, and unsaved work with it.
            .on_action(|_: &Quit, _, _| {})
            .on_action(|_: &CloseWindow, _, _| {})
            .on_key_down(cx.listener(|question, event: &KeyDownEvent, _, cx| {
                if let Some(index) = answer(&event.keystroke.key, &question.answers) {
                    cx.emit(PromptResponse(index));
                    cx.stop_propagation();
                }
            }))
            .w_96()
            .max_w_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .bg(theme.panel)
            .text_color(theme.text)
            .border_1()
            .border_color(theme.border)
            .rounded_lg()
            .cursor_default()
            // A text wraps when it has a width.
            .child(div().w_full().child(self.text.clone()))
            .children(self.detail.clone().map(|detail| {
                div()
                    .w_full()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(detail)
            }))
            .child(
                div()
                    .pt_2()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .text_sm()
                    .children(answers),
            );
        div()
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(opaque_grey(0.2, 0.5))
            .child(panel)
    }
}

impl EventEmitter<PromptResponse> for Question {}

impl Focusable for Question {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        desktop::key_bindings,
        view::tests::{Fixture, finish, open_view},
    };
    use gpui::TestAppContext;

    #[gpui::test]
    fn quitting_twice_does_not_get_around_the_question(cx: &mut TestAppContext) {
        let quits = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = quits.clone();
        cx.update(|cx| {
            cx.bind_keys(key_bindings());
            cx.set_prompt_builder(build);
            cx.on_action(move |_: &Quit, _| count.set(count.get() + 1));
        });
        let fixture = Fixture::new(3);
        let (view, cx) = open_view(Some(fixture.0.clone()), cx);
        finish(&view, cx);
        let mut question = view.update_in(cx, |_, window, cx| {
            window.focus(&cx.focus_handle(), cx);
            window.prompt(PromptLevel::Warning, "Save?", None, &["Save", "Cancel"], cx)
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-q ctrl-w ctrl-q");
        assert_eq!(quits.get(), 0);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(question.try_recv(), Ok(Some(1)));
    }

    #[test]
    fn escape_never_gives_an_answer_that_changes_something() {
        let answers = |labels: &[&str]| labels.iter().map(|&l| l.into()).collect::<Vec<_>>();
        let save = answers(&["Save", "Don’t Save", "Cancel"]);
        assert_eq!(answer("enter", &save), Some(0));
        assert_eq!(answer("escape", &save), Some(2));
        assert_eq!(answer("a", &save), None);
        assert_eq!(answer("escape", &answers(&["OK"])), Some(0));
        let replace = answers(&["Save As…", "Cancel", "Replace"]);
        assert_eq!(answer("escape", &replace), Some(1));
        let recover = answers(&["Recover", "Not Now", "Delete"]);
        assert_eq!(answer("escape", &recover), Some(1));
        let wait = answers(&["Keep Waiting", "Don’t Wait"]);
        assert_eq!(answer("escape", &wait), Some(0));
        let others = answers(&["Use Them Too", "Only This One"]);
        assert_eq!(answer("escape", &others), Some(1));
    }
}
