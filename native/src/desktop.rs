//! The application: its menus, key bindings and window.

use std::{cell::Cell, path::PathBuf, process::ExitCode, rc::Rc};

use gpui::{
    Bounds, CursorHideMode, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, actions, prelude::*, px, size,
};

use crate::{
    platform::{self, shortcut},
    view::WorkspaceView,
};

actions!(
    visual_manager,
    [
        Quit,
        CloseWindow,
        OpenFolder,
        SelectAll,
        Cancel,
        ZoomIn,
        ZoomOut,
        ActualSize,
        FitAll,
        FitSelection,
        ToggleDiagnostics,
    ]
);

pub fn run() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let directory = args.next().map(PathBuf::from);
    if args.next().is_some() {
        eprintln!("Usage: visual-manager-native [directory]");
        return ExitCode::FAILURE;
    }
    let application = match platform::application() {
        Ok(application) => application,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::FAILURE;
        }
    };
    let opened = Rc::new(Cell::new(false));
    let window_opened = opened.clone();
    application.run(move |cx| {
        cx.on_action(|_: &Quit, cx| cx.quit());
        // The space bar and shortcuts are used together with the pointer.
        cx.set_cursor_hide_mode(CursorHideMode::Never);
        cx.bind_keys(key_bindings());
        cx.set_menus([
            Menu::new("Visual Manager").items([MenuItem::action("Quit Visual Manager", Quit)]),
            Menu::new("File").items([
                MenuItem::action("Open Folder…", OpenFolder),
                MenuItem::action("Close Window", CloseWindow),
            ]),
            Menu::new("Edit").items([MenuItem::action("Select All", SelectAll)]),
            Menu::new("View").items([
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Actual Size", ActualSize),
                MenuItem::separator(),
                MenuItem::action("Fit All", FitAll),
                MenuItem::action("Fit Selection", FitSelection),
                MenuItem::separator(),
                MenuItem::action("Show Diagnostics", ToggleDiagnostics),
            ]),
        ]);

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
                let (directory, objects) = crate::workload::arguments(directory);
                let view = cx.new(|cx| WorkspaceView::new(directory, window, cx));
                #[cfg(feature = "workloads")]
                crate::workload::start(&view, objects, window, cx);
                view
            },
        );
        cx.spawn(async move |cx| match result.await {
            Ok(_) => window_opened.set(true),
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

/// macOS takes some combinations before any app sees them. **⌥⌘D**, for one,
/// hides the Dock.
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(shortcut!("q"), Quit, None),
        KeyBinding::new(shortcut!("w"), CloseWindow, None),
        KeyBinding::new(shortcut!("o"), OpenFolder, None),
        KeyBinding::new(shortcut!("a"), SelectAll, None),
        KeyBinding::new("escape", Cancel, None),
        KeyBinding::new(shortcut!("="), ZoomIn, None),
        KeyBinding::new(shortcut!("+"), ZoomIn, None),
        KeyBinding::new(shortcut!("-"), ZoomOut, None),
        KeyBinding::new(shortcut!("0"), ActualSize, None),
        KeyBinding::new(shortcut!("1"), FitAll, None),
        KeyBinding::new(shortcut!("2"), FitSelection, None),
        KeyBinding::new(shortcut!("shift-d"), ToggleDiagnostics, None),
    ]
}
