// No console window behind the app on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod core;
mod player;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    app::run()
}
