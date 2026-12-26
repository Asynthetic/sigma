//! What differs between macOS and Linux.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::Application;

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
pub use linux::*;

/// Free space for this user on the disk that has, or will have, a folder.
pub fn available_bytes(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let existing = folder.ancestors().find(|path| path.exists())?;
    let path = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
    let mut found = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the path ends with a zero byte, and the result is read only after the
    // call has filled it.
    let found = unsafe {
        if libc::statvfs(path.as_ptr(), found.as_mut_ptr()) != 0 {
            return None;
        }
        found.assume_init()
    };
    // The types differ between systems.
    #[allow(clippy::unnecessary_cast)]
    let (blocks, size) = (found.f_bavail as u64, found.f_frsize as u64);
    blocks.checked_mul(size)
}

#[cfg(target_os = "macos")]
mod macos {
    use std::rc::Rc;

    use super::*;

    pub const OPEN_SHORTCUT: &str = "⌘O";
    /// What may keep a folder from answering.
    pub const UNANSWERED: &str = "macOS may be asking for permission to read it.";
    /// The file panel says why it does not open.
    pub const TOO_SOON: Duration = Duration::ZERO;

    pub fn application() -> Result<Application, &'static str> {
        let platform = gpui_platform_macos::MacPlatform::new(false);
        Ok(Application::with_platform(Rc::new(platform)))
    }

    /// Where apps keep files that nobody has to see.
    pub fn data_folder() -> Option<PathBuf> {
        Some(std::env::home_dir()?.join("Library/Application Support"))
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
    /// Nobody closes a file panel this soon. The desktop portal, which shows it,
    /// reports a panel that it could not open like one that was cancelled.
    pub const TOO_SOON: Duration = Duration::from_millis(500);

    /// Runs on Wayland, or on X11 without it. GPUI panics when it finds neither.
    pub fn application() -> Result<Application, &'static str> {
        let named = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        if !["WAYLAND_DISPLAY", "DISPLAY"].into_iter().any(named) {
            return Err("There is no Wayland or X11 display to open a window on.");
        }
        let windowed = WindowingModes::WAYLAND | WindowingModes::X11;
        let platform = gpui_platform_linux::linux_platform(windowed);
        Ok(Application::with_platform(platform))
    }

    /// Where apps keep files that nobody has to see.
    pub fn data_folder() -> Option<PathBuf> {
        let named = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
        let home = || Some(std::env::home_dir()?.join(".local/state"));
        named.filter(|path| path.is_absolute()).or_else(home)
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
