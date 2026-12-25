//! What differs between macOS and Linux.

use gpui::Application;

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "macos")]
mod macos {
    use std::rc::Rc;

    use super::*;

    pub const OPEN_SHORTCUT: &str = "⌘O";
    /// What may keep a folder from answering.
    pub const UNANSWERED: &str = "macOS may be asking for permission to read it.";

    pub fn application() -> Application {
        Application::with_platform(Rc::new(gpui_platform_macos::MacPlatform::new(false)))
    }

    macro_rules! with_modifier {
        ($key:literal) => {
            concat!("cmd-", $key)
        };
    }
    /// The keys of a menu shortcut, with the modifier it has on this platform.
    pub(crate) use with_modifier as shortcut;
}

#[cfg(target_os = "linux")]
mod linux {
    use gpui::WindowingModes;

    use super::*;

    pub const OPEN_SHORTCUT: &str = "Ctrl+O";
    /// What may keep a folder from answering.
    pub const UNANSWERED: &str = "It may be on a network or a disk that does not respond.";

    /// Runs on Wayland, or on X11 without it. Without either the app cannot
    /// start, rather than run where nobody sees it.
    pub fn application() -> Application {
        let windowed = WindowingModes::WAYLAND | WindowingModes::X11;
        Application::with_platform(gpui_platform_linux::linux_platform(windowed))
    }

    /// Not the Super key, which desktops keep for themselves.
    macro_rules! with_modifier {
        ($key:literal) => {
            concat!("ctrl-", $key)
        };
    }
    /// The keys of a menu shortcut, with the modifier it has on this platform.
    pub(crate) use with_modifier as shortcut;
}
