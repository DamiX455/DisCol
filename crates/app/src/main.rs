#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
extern crate dl_core;

mod activity;
mod animated_bg;
mod audio;
mod audio_prefs;
mod bridge;
mod call;
mod call_stats;
#[allow(
    dead_code,
    reason = "msgs lo usa para los mensajes de sistema de llamada (tipo 3)"
)]
mod call_text;
mod cameras;
mod clipboard;
mod compose;
mod denoise;
mod duck;
mod exif;
mod extras;
mod files;
mod guard;
mod hotkeys;
mod images;
mod links;
mod modes;
mod music;
mod net;
#[cfg(test)]
mod net_mock;
mod notify;
mod perfmon;
mod plugins;
mod prefs;
mod profile_image;
mod qr_login;
mod season;
mod share;
mod soundboard;
mod sounds;
mod spell;
mod switcher;
mod system;
mod taskbar;
mod theme_image;
mod tls;
mod token;
mod translate;
mod tray;
mod ui;
mod updater;
mod video;
mod video_decode;
mod video_quality;
mod voice;
mod voice_note;
mod voice_session;
mod web_login;
mod webid;

use std::rc::Rc;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    // Before any thread or window: Slint's memory settings.
    system::prepare_process();
    #[cfg(windows)]
    if updater::rescue() {
        return Ok(());
    }
    // First of all: outside an image decode a panic aborts, even before
    // the tray icon exists (the tray adds its own hook on top).
    guard::configure(&guard::get());
    tray::install_base_panic_hook();
    // A second launch brings the running instance to the front and exits.
    if tray::signal_running_instance() {
        return Ok(());
    }
    let spawner: ui::Spawner = Rc::new(net::spawn);
    // Removes the tray icon and stops the network on every way out.
    let _cleanup = ui::CleanupGuard;
    ui::idioma::start();
    ui::install_tray();
    // Si la vez anterior se cortó con otra aplicación bajada, la devuelve.
    duck::recover();
    ui::start(spawner)?;
    // Hands idle memory back to Windows after start-up and on minimize.
    system::start_memory_care();
    // Closing the window only hides it; «Salir» in the tray menu (or
    // closing the login window) quits the loop.
    slint::run_event_loop_until_quit()
}
