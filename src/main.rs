mod db;
mod engine;
mod export;
mod import;
mod player;
mod recorder;
mod settings;
mod summarize;
mod transcribe;
mod tray;
mod ui;
mod voices;

use adw::prelude::*;
use engine::Engine;
use gtk::{gio, glib};
use std::cell::OnceCell;
use std::path::PathBuf;
use std::rc::Rc;

/// Também é o nome do arquivo .desktop: é assim que o Wayland acha o ícone da janela.
pub const APP_ID: &str = "br.com.jonathanramos.ata";

pub fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("ata")
}

fn main() -> glib::ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == voices::GPU_ARG) {
        std::process::exit(voices::gpu_process(&PathBuf::from(args.next().unwrap_or_default())));
    }
    glib::set_application_name("Ata");
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let state: Rc<OnceCell<Rc<ui::Ui>>> = Rc::default();

    // `startup` só roda na instância principal; as outras repassam os argumentos a ela.
    let ui = state.clone();
    app.connect_startup(move |app| {
        let (tx, rx) = async_channel::unbounded();
        match Engine::open(tx) {
            Ok(engine) => {
                let _ = ui.set(ui::Ui::new(app, engine, rx));
            }
            Err(e) => {
                eprintln!("{e}");
                engine::notify("Não consegui abrir a Ata", &e);
                std::process::exit(1);
            }
        }
    });
    app.connect_command_line(move |_, cmd| {
        let Some(ui) = state.get() else { return glib::ExitCode::FAILURE };
        let toggle = cmd.arguments().iter().any(|a| a == "--toggle");
        // `ata --toggle` com o app aberto não traz a janela: serve para atalho global
        if !toggle || !cmd.is_remote() {
            ui.present();
        }
        if toggle {
            let engine = ui.engine.clone();
            std::thread::spawn(move || engine.toggle());
        }
        glib::ExitCode::SUCCESS
    });
    app.run()
}
