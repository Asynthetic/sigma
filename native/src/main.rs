#[cfg(all(target_os = "macos", feature = "workloads"))]
mod browse;
#[cfg(target_os = "macos")]
mod canvas;
#[cfg(target_os = "macos")]
mod desktop;
#[cfg(target_os = "macos")]
mod files;
#[cfg(target_os = "macos")]
mod find;
#[cfg(target_os = "macos")]
mod loader;
#[cfg(target_os = "macos")]
mod pictures;
#[cfg(all(target_os = "macos", feature = "workloads"))]
mod reopen;
#[cfg(target_os = "macos")]
mod theme;
#[cfg(target_os = "macos")]
mod trace;
#[cfg(target_os = "macos")]
mod view;
#[cfg(all(target_os = "macos", feature = "workloads"))]
mod workload;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    desktop::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("The Visual Manager native prototype requires macOS.");
    std::process::ExitCode::FAILURE
}
