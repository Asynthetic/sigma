//! An experiment: plays videos in a GPUI window, without sound.
//!
//! ```text
//! playback <file>...            space plays and pauses, arrows seek, q quits
//! playback --script <file>...   opens, plays, seeks and closes each file and
//!                               prints what that took, without naming the file
//! playback --together <file>... the same for all files at once, in a grid
//! playback --surfaces <file>... follows the memory of frames, without a window
//! ```
//!
//! `--max <pixels>` limits the longest side of a surface. `--unconverted` shows
//! the decoder's surfaces as they are, and `--images` takes the way of still
//! images through the CPU. Both exist for comparison. `--defaults` keeps GPUI's
//! limit of 30 frames per second for a window that is not active.
//!
//! The window of a script never takes the focus, so it does not catch what someone
//! is typing, and stays above the others: a covered window gets no display ticks.

#[cfg(target_os = "macos")]
mod measure;
#[cfg(target_os = "macos")]
mod script;
#[cfg(target_os = "macos")]
mod stage;
#[cfg(target_os = "macos")]
mod surfaces;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This experiment requires macOS.");
}

#[cfg(target_os = "macos")]
fn main() {
    use std::{path::PathBuf, rc::Rc};

    use gpui::{
        Application, Bounds, TitlebarOptions, WindowBounds, WindowKind, WindowOptions, point,
        prelude::*, px, size,
    };
    use visual_manager_video::player::{Options, Output};

    let mut options = Options::default();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut mode = None;
    // Videos go on at their own rate while another window has the focus.
    let mut inactive = None;
    let mut arguments = std::env::args_os().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.to_str() {
            Some(flag @ ("--script" | "--together" | "--surfaces")) => mode = Some(flag.to_owned()),
            Some("--unconverted") => options.output = Output::Unconverted,
            Some("--defaults") => inactive = WindowOptions::default().inactive_frame_interval,
            Some("--images") => options.output = Output::Bgra,
            Some("--max") => {
                let value = arguments
                    .next()
                    .and_then(|value| value.to_str()?.parse().ok());
                options.max_pixel = value.expect("a number after --max");
            }
            _ => files.push(argument.into()),
        }
    }
    if files.is_empty() {
        eprintln!("Usage: playback [--script | --together | --surfaces] <file>...");
        std::process::exit(2);
    }
    if mode.as_deref() == Some("--surfaces") {
        return files
            .iter()
            .for_each(|file| surfaces::follow(file, options));
    }
    let platform = Rc::new(gpui_platform_macos::MacPlatform::new(false));
    Application::with_platform(platform).run(move |cx| {
        let scripted = mode.is_some();
        let mut bounds = Bounds::centered(None, size(px(1280.), px(720.)), cx);
        if scripted && let Some(display) = cx.primary_display() {
            let area = display.visible_bounds();
            let corner = size(px(960.), px(540.));
            let origin = area.bottom_right() - point(corner.width, corner.height);
            bounds = Bounds::new(origin, corner);
        }
        let window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                inactive_frame_interval: inactive,
                focus: !scripted,
                kind: match scripted {
                    true => WindowKind::PopUp,
                    false => WindowKind::Normal,
                },
                titlebar: Some(TitlebarOptions {
                    title: Some("Playback experiment".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                let stage = cx.new(|cx| stage::Stage::new(options, window, cx));
                match mode.as_deref() {
                    Some("--script") => {
                        let runs = files.into_iter().map(|file| vec![file]).collect();
                        script::start(&stage, runs, window, cx);
                    }
                    Some(_) => script::start(&stage, vec![files], window, cx),
                    None => stage.update(cx, |stage, cx| stage.open(&files, window, cx)),
                }
                stage
            },
        );
        cx.spawn(async move |cx| {
            if let Err(error) = window.await {
                eprintln!("Could not open the window: {error:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        if !scripted {
            cx.activate(true);
        }
    });
}
