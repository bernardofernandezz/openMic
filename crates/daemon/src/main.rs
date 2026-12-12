//! `openmicd`: applies openMic settings to the microphone, whether or not
//! the window is open.

mod app;
mod audio;
mod backends;
mod calibration;
mod ipc;
mod processor;

use anyhow::Result;
use app::{App, Event};
use openmic_core::config::{Config, config_path};
use pipewire as pw;
use pw::loop_::{Signal, Timeout};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,tract=warn"))
        // Logs from the audio thread whenever the voice is loud.
        .filter_module("df", log::LevelFilter::Off)
        .init();
    if std::env::args()
        .nth(1)
        .is_some_and(|a| a == "--version" || a == "-V")
    {
        println!("openmicd {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if let Err(e) = run() {
        log::error!("{e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None)?;
    let inbox: Rc<RefCell<VecDeque<Event>>> = Rc::default();

    // Other threads → loop. Waking the loop is part of sending.
    let (tx, rx) = pw::channel::channel::<Event>();
    let queue = inbox.clone();
    let _receiver = rx.attach(main_loop.loop_(), move |e| queue.borrow_mut().push_back(e));
    let tx = Mutex::new(tx);
    let send: Arc<dyn Fn(Event) + Send + Sync> = Arc::new(move |e| {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(e);
        }
    });
    let _signals = [Signal::INT, Signal::TERM].map(|s| {
        let queue = inbox.clone();
        main_loop
            .loop_()
            .add_signal_local(s, move || queue.borrow_mut().push_back(Event::Quit))
    });

    let clients = send.clone();
    let _server = ipc::Server::start(move |e| clients(Event::Client(e)))?;

    let path = config_path();
    let (config, warning) = Config::load(&path);
    if let Some(w) = warning {
        log::warn!("{w}");
    }
    let mut app = App::new(main_loop.clone(), config, path, send);
    loop {
        app.step();
        main_loop.loop_().iterate(match app.timeout() {
            Some(t) => Timeout::Finite(t),
            None => Timeout::Infinite,
        });
        loop {
            let Some(event) = inbox.borrow_mut().pop_front() else {
                break;
            };
            if matches!(event, Event::Quit) {
                app.save();
                return Ok(());
            }
            app.handle(event);
        }
    }
}
