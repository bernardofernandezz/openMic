//! openMic: the window. Audio and settings live in the `openmicd`
//! daemon; this process only shows them and asks for changes.

mod app;
mod client;
mod format;
mod sync;
mod theme;
mod widgets;

use gtk4 as gtk;
use gtk4::prelude::*;
use libadwaita as adw;
use std::cell::RefCell;

pub const APP_ID: &str = "io.github.bernardofernandezz.OpenMic";

fn main() -> gtk::glib::ExitCode {
    // The program only speaks Portuguese, so the toolkit's own texts (about
    // dialog, text menus, key names) must not follow another system language.
    // SAFETY: nothing else is running yet.
    unsafe { std::env::set_var("LANGUAGE", "pt_BR") };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_startup(|app| {
        install_icons();
        theme::install();
        gtk::Window::set_default_icon_name(APP_ID);
        for (action, keys, _) in app::dialogs::SHORTCUTS {
            app.set_accels_for_action(action, &[keys]);
        }
    });
    // A second launch raises the window of the first one.
    let window: RefCell<Option<std::rc::Rc<app::window::MainWindow>>> = RefCell::default();
    app.connect_activate(move |app| {
        let mut slot = window.borrow_mut();
        slot.get_or_insert_with(|| app::window::MainWindow::new(app))
            .present();
    });
    app.run()
}

/// The app icon and the program's own symbolic icons, also when not installed.
fn install_icons() {
    let bytes = gtk::glib::Bytes::from_static(include_bytes!(concat!(
        env!("OUT_DIR"),
        "/openmic.gresource"
    )));
    match gtk::gio::Resource::from_data(&bytes) {
        Ok(resource) => gtk::gio::resources_register(&resource),
        Err(e) => log::warn!("bundled icons: {e}"),
    }
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::IconTheme::for_display(&display)
            .add_resource_path("/io/github/bernardofernandezz/OpenMic/icons");
    }
}
