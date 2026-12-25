#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autoconfig;
mod config;
mod filters;
mod imap;
#[cfg(test)]
mod live;
mod mime;
mod model;
mod notify;
mod page;
mod richtext;
mod smtp;
mod utf7;

use slint::ComponentHandle;

fn main() -> Result<(), slint::PlatformError> {
    let _ = imap::crypto().install_default();
    let app = app::App::new()?;
    app::place(app.ui.window(), 1240.0, 760.0);
    app.ui.show()?;
    app.start();
    // Returns once the last window is closed, so a message being written keeps the program open.
    slint::run_event_loop()?;
    app::App::close();
    Ok(())
}
