//! What the system asks of the app from outside its window: to open something
//! from the Finder, and to come back when its icon in the Dock is clicked.
//!
//! macOS does not pass a document as an argument. It sends URLs, before there is
//! a window if the document starts the app. They wait here until the window can
//! take them, and then go the same way as a path that the user chose in the file
//! panel. That way asks about unsaved work first.
//!
//! The app has one window, which shows one workspace. Of several files that are
//! opened together it shows the first and names the others. Of several requests
//! it follows the last.

use std::{
    cell::RefCell,
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    rc::Rc,
};

use gpui::{App, AsyncApp, WindowHandle};

use crate::view::WorkspaceView;

/// How many of the files that stay closed are listed by name.
const NAMED: usize = 3;

/// Holds what the system wants to have opened until the window can take it.
#[derive(Clone, Default)]
pub struct Requests(Rc<RefCell<State>>);

#[derive(Default)]
struct State {
    /// AppKit takes an argument of the process for a document and sends it back as
    /// a URL. Until the window is there, URLs are ignored if there was one.
    echoes: bool,
    /// The last request, until it is passed on.
    request: Option<Request>,
    window: Option<(AsyncApp, WindowHandle<WorkspaceView>)>,
}

struct Request {
    path: PathBuf,
    /// What was to be opened with it.
    others: Vec<PathBuf>,
}

impl Requests {
    /// `argument` says whether the process was started with a path.
    pub fn new(argument: bool) -> Self {
        let requests = Self::default();
        requests.0.borrow_mut().echoes = argument;
        requests
    }

    /// Takes note of URLs. Does not touch the app, which may be busy.
    pub fn receive(&self, urls: &[String]) {
        let mut paths = urls.iter().filter_map(|url| path_of(url));
        let Some(path) = paths.next() else { return };
        let others = paths.collect();
        let mut state = self.0.borrow_mut();
        if state.echoes && state.window.is_none() {
            return;
        }
        state.request = Some(Request { path, others });
        if let Some((app, _)) = &state.window {
            let requests = self.clone();
            let deliver = async move |cx: &mut AsyncApp| cx.update(|cx| requests.deliver(true, cx));
            app.spawn(deliver).detach();
        }
    }

    /// Something is to be opened as soon as there is a window.
    pub fn is_waiting(&self) -> bool {
        self.0.borrow().request.is_some()
    }

    /// Passes requests on to this window from now on.
    pub fn connect(&self, window: WindowHandle<WorkspaceView>, cx: &mut App) {
        self.0.borrow_mut().window = Some((cx.to_async(), window));
        if let Ok(view) = window.entity(cx) {
            let requests = self.clone();
            // The view redraws when a question has been answered or a save is done.
            cx.observe(&view, move |_, cx| requests.deliver(false, cx))
                .detach();
        }
        self.deliver(true, cx);
    }

    /// Opens what was asked for unless the window has to finish something first. A
    /// `new` request replaces one that is still being read, like another choice in
    /// the file panel. One that had to wait does not, because the answer to the
    /// question it waited for may have been to open something.
    fn deliver(&self, new: bool, cx: &mut App) {
        if !self.is_waiting() {
            return;
        }
        let Some((_, window)) = self.0.borrow().window else {
            return;
        };
        // Fails only if the window has been closed.
        let _ = window.update(cx, |view, window, cx| {
            if new {
                window.activate_window(); // It may be minimized.
            }
            // Showing another workspace drops everything that waits in the view.
            if view.is_asking() || view.is_saving() || (!new && view.is_opening()) {
                return;
            }
            let Some(request) = self.0.borrow_mut().request.take() else {
                return;
            };
            if !request.others.is_empty() {
                let (what, why) = describe(&request);
                view.explain(&what, &why, window, cx);
            }
            view.open_path(request.path, window, cx);
        });
    }
}

/// Shows the window again. macOS calls this when the icon in the Dock is clicked,
/// or the app is started once more, and no window is visible.
pub fn reopen(cx: &mut App) {
    for window in cx.windows() {
        // Fails only if the window has just been closed.
        let _ = window.update(cx, |_, window, _| window.activate_window());
    }
}

/// Says which file opens and which ones stay closed.
fn describe(request: &Request) -> (String, String) {
    let name = |path: &Path| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        format!("“{}”", name.to_string_lossy())
    };
    let others = &request.others;
    let mut closed: Vec<_> = others.iter().take(NAMED).map(|path| name(path)).collect();
    if let more @ 1.. = others.len().saturating_sub(NAMED) {
        closed.push(format!("{more} more"));
    }
    (
        format!("Only {} will be opened", name(&request.path)),
        format!(
            "Visual Manager shows one folder or workspace at a time. Not opened: {}.",
            closed.join(", ")
        ),
    )
}

/// The path that a `file:` URL stands for. Names are bytes on disk, so they are
/// decoded as such: not every one is valid UTF-8, and the same letters can be
/// spelled in several ways.
fn path_of(url: &str) -> Option<PathBuf> {
    const SCHEME: &str = "file://";
    let scheme = url.get(..SCHEME.len())?;
    let rest = &url[SCHEME.len()..];
    let (host, path) = rest.split_at(rest.find('/')?);
    let local = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    if !scheme.eq_ignore_ascii_case(SCHEME) || !local {
        return None;
    }
    // In a name, both are written as an escape.
    let path = path.split(['?', '#']).next()?;
    let mut bytes = decode(path)?;
    // Folders end with a slash, which a chosen path does not have.
    while bytes.len() > 1 && bytes.ends_with(b"/") {
        bytes.pop();
    }
    Some(OsString::from_vec(bytes).into())
}

/// Replaces escapes such as `%20`. A damaged one, or one for a zero byte, cannot
/// stand for a file.
fn decode(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: Option<u8>| char::from(byte?).to_digit(16);
    let mut bytes = text.bytes();
    let mut decoded = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'%' => {
                let value = digit(bytes.next())? * 16 + digit(bytes.next())?;
                u8::try_from(value).ok()?
            }
            byte => byte,
        });
    }
    (!decoded.contains(&0)).then_some(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{Fixture, center, drag, finish, open_view, tiles};
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext};
    use std::os::unix::ffi::OsStrExt;
    use visual_manager_core::{
        canvas::Canvas,
        store::{self, Replace},
        workspace::Workspace,
    };

    type View = Entity<WorkspaceView>;

    /// As `NSURL` writes it.
    fn url(path: &Path) -> String {
        let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte);
        let bytes = path.as_os_str().as_bytes().iter();
        let escaped = bytes.map(|&byte| match plain(byte) {
            true => char::from(byte).to_string(),
            false => format!("%{byte:02X}"),
        });
        format!("file://{}", escaped.collect::<String>())
    }

    fn urls(paths: &[&Path]) -> Vec<String> {
        paths.iter().map(|path| url(path)).collect()
    }

    /// A window that takes requests, with an optional folder.
    fn window<'a>(
        requests: &Requests,
        folder: Option<&Fixture>,
        cx: &'a mut TestAppContext,
    ) -> (View, &'a mut VisualTestContext) {
        let (view, cx) = open_view(folder.map(|folder| folder.0.clone()), cx);
        finish(&view, cx);
        connect(requests, cx);
        (view, cx)
    }

    fn connect(requests: &Requests, cx: &mut VisualTestContext) {
        let handle = cx.update(|window, _| window.window_handle());
        let handle = handle.downcast::<WorkspaceView>().unwrap();
        cx.cx.update(|cx| requests.connect(handle, cx));
        cx.run_until_parked();
    }

    fn receive(requests: &Requests, paths: &[&Path], cx: &mut VisualTestContext) {
        requests.receive(&urls(paths));
        cx.run_until_parked();
    }

    fn edit(view: &View, cx: &mut VisualTestContext) {
        let (from, by) = (center(view, 0, cx), (300., 0.));
        drag(cx, MouseButton::Left, from, by);
        let to = from + gpui::point(gpui::px(by.0), gpui::px(by.1));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        assert!(view.read_with(cx, |view, _| view.is_edited()));
    }

    fn name(view: &View, cx: &mut VisualTestContext) -> String {
        finish(view, cx);
        view.read_with(cx, |view, _| view.name.clone())
    }

    fn question(cx: &VisualTestContext) -> String {
        cx.pending_prompt().expect("a question").0
    }

    fn answer(answer: &str, cx: &mut VisualTestContext) {
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
    }

    /// Writes an empty workspace.
    fn workspace(folder: &Fixture, name: &str) -> PathBuf {
        let path = folder.0.join(name);
        let document = Workspace::default().snapshot(Canvas::default().looks_at());
        store::save(&document, &path, Replace::Nothing).unwrap();
        path
    }

    #[test]
    fn file_urls_become_the_paths_they_stand_for() {
        let path = |url| path_of(url).map(|path| path.as_os_str().as_bytes().to_vec());
        for (url, expected) in [
            ("file:///a/My%20work.vmanager", "/a/My work.vmanager"),
            ("file://localhost/a%25b%3f%23%2B+c", "/a%b?#++c"),
            ("FILE:///Volumes/Disk/folder/", "/Volumes/Disk/folder"),
            ("file:///", "/"),
            ("file:///a/b.vmanager?query#part", "/a/b.vmanager"),
            // Composed and decomposed, which are different bytes.
            ("file:///Z%C3%BCrich", "/Z\u{fc}rich"),
            ("file:///Zu%CC%88rich", "/Zu\u{308}rich"),
            ("file:///%E5%86%99%E7%9C%9F/%F0%9F%93%B7", "/写真/📷"),
        ] {
            assert_eq!(path(url), Some(expected.as_bytes().to_vec()), "{url}");
        }
        assert_eq!(path("file:///%FFa"), Some(b"/\xffa".to_vec()));
        for url in [
            "",
            "file:",
            "file://",
            "https://example.com/a",
            "file://server/share/a",
            "file:///a%2",
            "file:///a%zz",
            "file:///a%00b",
            "é",
        ] {
            assert_eq!(path(url), None, "{url}");
        }
    }

    #[gpui::test]
    fn a_document_that_starts_the_app_waits_for_the_window(cx: &mut TestAppContext) {
        let folder = Fixture::new(0);
        let file = workspace(&folder, "Zürich 写真 100%.vmanager");
        let requests = Requests::new(false);
        requests.receive(&urls(&[&file]));
        assert!(requests.is_waiting());
        let (view, cx) = window(&requests, None, cx);
        assert_eq!(name(&view, cx), "Zürich 写真 100%");
        assert!(!requests.is_waiting() && !cx.has_pending_prompt());
    }

    #[gpui::test]
    fn an_argument_is_not_opened_again_as_a_document(cx: &mut TestAppContext) {
        let (folder, later) = (Fixture::new(2), Fixture::new(3));
        let requests = Requests::new(true);
        requests.receive(&urls(&[&folder.0]));
        assert!(!requests.is_waiting());
        let (view, cx) = window(&requests, Some(&folder), cx);
        receive(&requests, &[&later.0], cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 3, "a real request counts");
    }

    #[gpui::test]
    fn opening_from_outside_asks_about_unsaved_work(cx: &mut TestAppContext) {
        let (media, other) = (Fixture::new(3), Fixture::new(7));
        let requests = Requests::default();
        let (view, cx) = window(&requests, Some(&media), cx);
        edit(&view, cx);

        receive(&requests, &[&other.0], cx);
        assert!(question(cx).starts_with("Save the changes"));
        answer("Cancel", cx);
        assert_eq!(tiles(&view, cx), 3);
        assert!(view.read_with(cx, |view, _| view.is_edited()));

        receive(&requests, &[&other.0], cx);
        answer("Don’t Save", cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 7);
    }

    #[gpui::test]
    fn the_last_request_during_a_question_is_followed_after_it(cx: &mut TestAppContext) {
        let (media, first) = (Fixture::new(3), Fixture::new(5));
        let (second, third) = (Fixture::new(6), Fixture::new(7));
        let requests = Requests::default();
        let (view, cx) = window(&requests, Some(&media), cx);
        edit(&view, cx);
        receive(&requests, &[&first.0], cx);
        receive(&requests, &[&second.0], cx);
        receive(&requests, &[&third.0], cx);
        assert!(requests.is_waiting());
        assert_eq!(tiles(&view, cx), 3);

        answer("Don’t Save", cx);
        finish(&view, cx);
        assert!(!requests.is_waiting() && !cx.has_pending_prompt());
        assert_eq!(tiles(&view, cx), 7);
    }

    #[gpui::test]
    fn saving_first_loses_neither_the_work_nor_the_request(cx: &mut TestAppContext) {
        let (media, elsewhere) = (Fixture::new(3), Fixture::new(0));
        let (first, second) = (Fixture::new(5), Fixture::new(6));
        let requests = Requests::default();
        let (view, cx) = window(&requests, Some(&media), cx);
        edit(&view, cx);
        receive(&requests, &[&first.0], cx);
        receive(&requests, &[&second.0], cx);
        answer("Save", cx);
        let file = elsewhere.0.join("a.vmanager");
        let to = file.clone();
        cx.simulate_new_path_selection(|_| Some(to));
        cx.run_until_parked();
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 6);

        receive(&requests, &[&file], cx);
        finish(&view, cx);
        assert_eq!(tiles(&view, cx), 3, "it was saved");
    }

    #[gpui::test]
    fn of_several_files_the_first_opens_and_the_others_are_named(cx: &mut TestAppContext) {
        let folder = Fixture::new(0);
        let names = ["a", "b", "c", "d", "e", "f"];
        let files = names.map(|name| workspace(&folder, &format!("{name}.vmanager")));
        let requests = Requests::default();
        let (view, cx) = window(&requests, None, cx);
        receive(&requests, &files.each_ref().map(PathBuf::as_path), cx);
        let (what, why) = cx.pending_prompt().unwrap();
        assert_eq!(what, "Only “a.vmanager” will be opened");
        assert!(why.ends_with("“b.vmanager”, “c.vmanager”, “d.vmanager”, 2 more."));
        answer("OK", cx);
        assert_eq!(name(&view, cx), "a");
    }

    #[gpui::test]
    fn what_cannot_be_opened_is_explained(cx: &mut TestAppContext) {
        let media = Fixture::new(3);
        let requests = Requests::default();
        let (view, cx) = window(&requests, Some(&media), cx);
        receive(&requests, &[&media.0.join("gone.vmanager")], cx);
        assert_eq!(question(cx), "The file could not be opened");
        answer("OK", cx);
        assert_eq!(tiles(&view, cx), 3);
        requests.receive(&["https://example.com/".into()]);
        assert!(!requests.is_waiting());
    }

    #[gpui::test]
    fn the_window_returns_for_the_dock_and_for_documents(cx: &mut TestAppContext) {
        let folder = Fixture::new(2);
        let requests = Requests::default();
        let (view, cx) = window(&requests, None, cx);
        let is_active =
            |cx: &mut VisualTestContext| cx.update(|window, _| window.is_window_active());
        cx.deactivate_window();
        assert!(!is_active(cx));
        cx.cx.update(reopen);
        cx.run_until_parked();
        assert!(is_active(cx));

        cx.deactivate_window();
        receive(&requests, &[&folder.0], cx);
        finish(&view, cx);
        assert!(is_active(cx));
        assert_eq!(tiles(&view, cx), 2);
    }

    #[gpui::test]
    fn requests_after_the_window_has_closed_do_nothing(cx: &mut TestAppContext) {
        let folder = Fixture::new(2);
        let requests = Requests::default();
        let (view, cx) = window(&requests, None, cx);
        let weak = view.downgrade();
        drop(view);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert!(weak.upgrade().is_none(), "requests do not keep the view");
        requests.receive(&urls(&[&folder.0]));
        cx.cx.run_until_parked();
        cx.cx.update(reopen);
    }

    #[test]
    fn names_that_are_not_utf8_can_be_shown() {
        let request = Request {
            path: OsString::from_vec(b"/a/\xff.vmanager".to_vec()).into(),
            others: vec!["/".into()],
        };
        let (what, why) = describe(&request);
        assert!(what.contains("\u{fffd}.vmanager") && why.ends_with("“/”."));
    }
}
