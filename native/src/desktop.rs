//! The application: its menus, key bindings and window.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    process::ExitCode,
    rc::Rc,
};

use gpui::{
    AnyView, App, Bounds, CursorHideMode, KeyBinding, Menu, MenuItem, TitlebarOptions, Window,
    WindowBounds, WindowOptions, actions, prelude::*, px, size,
};

use visual_manager_core::cache::Usage;

use crate::{
    find::CONTEXT,
    launch::{self, Requests},
    loader,
    platform::{self, shortcut},
    view::WorkspaceView,
};

actions!(
    visual_manager,
    [
        Quit,
        CloseWindow,
        New,
        Open,
        OpenFile,
        Save,
        SaveAs,
        RecoverWork,
        Undo,
        Redo,
        Duplicate,
        Remove,
        SelectAll,
        Reveal,
        LocateFile,
        CheckFiles,
        ClearCache,
        FindFile,
        FindNext,
        FindPrevious,
        StopFinding,
        EraseLetter,
        ToggleFlag,
        RemoveFlag,
        ShowFlagged,
        ToggleInspector,
        ToggleComparison,
        CompareNext,
        ComparePrevious,
        SwitchSide,
        LinkSides,
        TurnRight,
        TurnLeft,
        TurnBack,
        LayOut,
        LayOutCopies,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        Cancel,
        ZoomIn,
        ZoomOut,
        ActualSize,
        FitAll,
        FitSelection,
        ToggleDiagnostics,
        TogglePlayback,
        SeekBack,
        SeekForward,
        ReturnToPoster,
    ]
);

/// Argument for what the menu does on macOS. There is no menu on Linux.
const CLEAR_CACHE: &str = "--clear-preview-cache";

pub fn describe_cleared(removed: &Usage) -> String {
    match removed.entries {
        0 => "There were no stored previews.".into(),
        count => format!(
            "Removed {count} stored preview file{}, {} MiB.",
            if count == 1 { "" } else { "s" },
            removed.bytes.div_ceil(1 << 20)
        ),
    }
}

pub fn run() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().map(PathBuf::from);
    if args.next().is_some() {
        eprintln!("Usage: visual-manager-native [folder or workspace | {CLEAR_CACHE}]");
        return ExitCode::FAILURE;
    }
    // Before a display is needed.
    if path
        .as_ref()
        .is_some_and(|path| path == Path::new(CLEAR_CACHE))
    {
        return match loader::clear_cache() {
            Ok(removed) => {
                println!("{}", describe_cleared(&removed));
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Could not clear the preview cache: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let application = match platform::application() {
        Ok(application) => application,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::FAILURE;
        }
    };
    // Before the app runs, because a document that starts it arrives first.
    let requests = Requests::default();
    let inbox = requests.clone();
    application.on_open_urls(move |urls| inbox.receive(&urls));
    application.on_reopen(launch::reopen);
    let opened = Rc::new(Cell::new(false));
    let window_opened = opened.clone();
    application.run(move |cx| {
        cx.on_action(|_: &Quit, cx| quit(cx));
        // The space bar and shortcuts are used together with the pointer.
        cx.set_cursor_hide_mode(CursorHideMode::Never);
        cx.bind_keys(key_bindings());
        #[cfg(target_os = "linux")]
        cx.set_prompt_builder(crate::prompt::build);
        cx.set_menus([
            Menu::new("Visual Manager").items([MenuItem::action("Quit Visual Manager", Quit)]),
            Menu::new("File").items([
                MenuItem::action("New Workspace", New),
                MenuItem::action("Open Folder or Workspace…", Open),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
                MenuItem::action("Save", Save),
                MenuItem::action("Save As…", SaveAs),
                MenuItem::separator(),
                MenuItem::action("Recover Unsaved Work…", RecoverWork),
                MenuItem::separator(),
                MenuItem::action("Reveal in Finder", Reveal),
                MenuItem::action("Locate Missing File…", LocateFile),
                MenuItem::action("Look for Files Again", CheckFiles),
                MenuItem::separator(),
                MenuItem::action("Clear Preview Cache", ClearCache),
            ]),
            Menu::new("Edit").items([
                MenuItem::action("Undo", Undo),
                MenuItem::action("Redo", Redo),
                MenuItem::separator(),
                MenuItem::action("Duplicate", Duplicate),
                MenuItem::action("Remove from Workspace", Remove),
                MenuItem::action("Select All", SelectAll),
                MenuItem::separator(),
                MenuItem::action("Find by Name…", FindFile),
            ]),
            Menu::new("Photo").items([
                MenuItem::action("Flag or Unflag", ToggleFlag),
                MenuItem::action("Remove Flag", RemoveFlag),
                MenuItem::separator(),
                MenuItem::action("Rotate Clockwise", TurnRight),
                MenuItem::action("Rotate Counterclockwise", TurnLeft),
                MenuItem::action("Reset Rotation", TurnBack),
                MenuItem::separator(),
                MenuItem::action("Arrange as Contact Sheet", LayOut),
                MenuItem::action("New Contact Sheet of Copies", LayOutCopies),
            ]),
            Menu::new("View").items([
                MenuItem::action("Show Only Flagged or All", ShowFlagged),
                MenuItem::action("Show or Hide Info", ToggleInspector),
                MenuItem::separator(),
                MenuItem::action("Compare Selected Photos or Stop", ToggleComparison),
                MenuItem::action("Next Candidate", CompareNext),
                MenuItem::action("Previous Candidate", ComparePrevious),
                MenuItem::action("Other Side", SwitchSide),
                MenuItem::action("Link or Unlink Sides", LinkSides),
                MenuItem::separator(),
                MenuItem::separator(),
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Actual Size", ActualSize),
                MenuItem::separator(),
                MenuItem::action("Fit All", FitAll),
                MenuItem::action("Fit Selection", FitSelection),
                MenuItem::separator(),
                MenuItem::action("Show Diagnostics", ToggleDiagnostics),
            ]),
            Menu::new("Playback").items([
                MenuItem::action("Play/Pause", TogglePlayback),
                MenuItem::separator(),
                MenuItem::action("Back 5 s", SeekBack),
                MenuItem::action("Forward 5 s", SeekForward),
                MenuItem::separator(),
                MenuItem::action("Return to Poster", ReturnToPoster),
            ]),
        ]);

        let documents = requests.clone();
        let bounds = Bounds::centered(None, size(px(1200.0), px(800.0)), cx);
        let result = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Visual Manager".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                #[cfg(feature = "workloads")]
                let (path, objects) = crate::workload::arguments(path);
                let quietly = path.is_some() || documents.is_waiting();
                let view = cx.new(|cx| WorkspaceView::new(path, window, cx));
                if let Some(folder) = recovery_folder() {
                    view.update(cx, |view, cx| {
                        view.recover_from(folder, quietly, window, cx)
                    });
                }
                #[cfg(feature = "workloads")]
                crate::workload::start(&view, objects, window, cx);
                view
            },
        );
        cx.spawn(async move |cx| match result.await {
            Ok(window) => {
                window_opened.set(true);
                cx.update(|cx| requests.connect(window, cx));
            }
            Err(error) => {
                eprintln!("Could not open the Visual Manager window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    if opened.get() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Quits when no window has done so. macOS sends the shortcut here while the window
/// is minimized, and that window may hold unsaved work.
pub fn quit(cx: &mut App) {
    cx.defer(|cx| {
        let asked = cx.windows().into_iter().any(|window| {
            let ask = |root: AnyView, window: &mut Window, cx: &mut App| {
                let view = root.downcast::<WorkspaceView>().ok()?;
                window.activate_window(); // The question would not be seen.
                view.update(cx, |view, cx| view.ask_to_quit(window, cx));
                Some(())
            };
            window.update(cx, ask).is_ok_and(|asked| asked.is_some())
        });
        if !asked {
            cx.quit();
        }
    });
}

/// Only this app uses it, unlike the folders that the user chooses.
fn recovery_folder() -> Option<PathBuf> {
    if cfg!(feature = "workloads") {
        return None; // A measurement leaves nothing behind.
    }
    let app = "com.asynthetic.visual-manager.native";
    Some(platform::data_folder()?.join(app).join("Recovery"))
}

/// While photos are compared, some keys mean something else.
const COMPARING: &str = "Comparing";

/// For keys that would otherwise be typed into the search field. A negation alone
/// matches nothing.
const ELSEWHERE: Option<&str> = Some("Workspace && !Find");

/// macOS takes some combinations before any app sees them. **⌥⌘D**, for one,
/// hides the Dock.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(shortcut!("q"), Quit, None),
        KeyBinding::new(shortcut!("w"), CloseWindow, None),
        KeyBinding::new(shortcut!("n"), New, None),
        KeyBinding::new(shortcut!("o"), Open, None),
        // For systems whose panel shows either files or folders.
        KeyBinding::new(shortcut!("shift-o"), OpenFile, None),
        KeyBinding::new(shortcut!("s"), Save, None),
        KeyBinding::new(shortcut!("shift-s"), SaveAs, None),
        KeyBinding::new(shortcut!("z"), Undo, None),
        KeyBinding::new(shortcut!("shift-z"), Redo, None),
        KeyBinding::new(shortcut!("d"), Duplicate, None),
        KeyBinding::new("backspace", Remove, None),
        KeyBinding::new("delete", Remove, None),
        KeyBinding::new(shortcut!("shift-r"), Reveal, None),
        KeyBinding::new(shortcut!("r"), CheckFiles, None),
        KeyBinding::new(shortcut!("f"), FindFile, None),
        KeyBinding::new("left", SelectLeft, None),
        KeyBinding::new("right", SelectRight, None),
        KeyBinding::new("up", SelectUp, None),
        KeyBinding::new("down", SelectDown, None),
        KeyBinding::new(shortcut!("a"), SelectAll, None),
        KeyBinding::new("escape", Cancel, None),
        KeyBinding::new(shortcut!("="), ZoomIn, None),
        KeyBinding::new(shortcut!("+"), ZoomIn, None),
        KeyBinding::new(shortcut!("-"), ZoomOut, None),
        KeyBinding::new(shortcut!("0"), ActualSize, None),
        KeyBinding::new(shortcut!("1"), FitAll, None),
        KeyBinding::new(shortcut!("2"), FitSelection, None),
        KeyBinding::new(shortcut!("shift-d"), ToggleDiagnostics, None),
        KeyBinding::new("f", ToggleFlag, ELSEWHERE),
        KeyBinding::new("shift-f", ShowFlagged, ELSEWHERE),
        KeyBinding::new("i", ToggleInspector, ELSEWHERE),
        KeyBinding::new("c", ToggleComparison, ELSEWHERE),
        KeyBinding::new("tab", SwitchSide, Some(COMPARING)),
        KeyBinding::new("left", ComparePrevious, Some(COMPARING)),
        KeyBinding::new("right", CompareNext, Some(COMPARING)),
        KeyBinding::new("shift-l", LinkSides, Some(COMPARING)),
        KeyBinding::new("r", TurnRight, ELSEWHERE),
        KeyBinding::new("shift-r", TurnLeft, ELSEWHERE),
        KeyBinding::new(shortcut!("l"), LayOut, None),
        KeyBinding::new(shortcut!("shift-l"), LayOutCopies, None),
        // Keys without a modifier must not work in the find bar, which types them.
        // `!Find` alone never matches, because it needs some context to look at. A
        // tap of the space bar plays and pauses as well, see `Tap`.
        KeyBinding::new("k", TogglePlayback, ELSEWHERE),
        KeyBinding::new("j", SeekBack, ELSEWHERE),
        KeyBinding::new("l", SeekForward, ELSEWHERE),
        // The last one wins where several fit, so these stay at the end.
        KeyBinding::new("enter", FindNext, Some(CONTEXT)),
        KeyBinding::new("shift-enter", FindPrevious, Some(CONTEXT)),
        KeyBinding::new("escape", StopFinding, Some(CONTEXT)),
        KeyBinding::new("backspace", EraseLetter, Some(CONTEXT)),
    ]
}
