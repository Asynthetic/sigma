// Each platform has its own media crate with the same functions and types. The
// other modules know both under this name.
#[cfg(target_os = "linux")]
extern crate visual_manager_media_linux as visual_manager_media;

#[cfg(all(any(target_os = "macos", target_os = "linux"), feature = "workloads"))]
mod browse;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod canvas;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod compare;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod desktop;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod files;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod find;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod inspect;
#[cfg(all(test, target_os = "macos", feature = "workloads"))]
mod journey;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod launch;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod loader;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod pictures;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod platform;
#[cfg(target_os = "macos")]
mod playback;
#[cfg(target_os = "linux")]
#[path = "no_playback.rs"]
mod playback;
#[cfg(target_os = "linux")]
mod prompt;
#[cfg(all(any(target_os = "macos", target_os = "linux"), feature = "workloads"))]
mod reopen;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod theme;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod trace;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod view;
#[cfg(all(target_os = "macos", feature = "workloads"))]
mod watch;
#[cfg(all(any(target_os = "macos", target_os = "linux"), feature = "workloads"))]
mod workload;

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn main() -> std::process::ExitCode {
    desktop::run()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn main() -> std::process::ExitCode {
    eprintln!("The Visual Manager native prototype requires macOS or Linux.");
    std::process::ExitCode::FAILURE
}
