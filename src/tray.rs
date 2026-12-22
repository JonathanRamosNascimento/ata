//! Ícone na bandeja (StatusNotifierItem). Sem bandeja no ambiente, o app funciona igual.

use crate::engine::{Engine, Event};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::{gio, glib};
use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use std::sync::Arc;

pub struct Tray {
    engine: Arc<Engine>,
    icon: Vec<ksni::Icon>,
    pub recording: bool,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        crate::APP_ID.into()
    }
    fn title(&self) -> String {
        if self.recording { "Ata: gravando" } else { "Ata" }.into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.engine.send(Event::ShowWindow);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        let item = |label: &str, run: fn(&Engine)| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |t: &mut Self| {
                    let engine = t.engine.clone();
                    std::thread::spawn(move || run(&engine));
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            item(if self.recording { "Parar gravação" } else { "Gravar reunião" }, Engine::toggle),
            item("Abrir a Ata", |e| e.send(Event::ShowWindow)),
            item("Sair", |e| {
                let _ = e.stop();
                e.send(Event::Quit);
            }),
        ]
    }
}

pub fn spawn(engine: Arc<Engine>) -> Option<Handle<Tray>> {
    let icon = icon().into_iter().collect();
    Tray { engine, icon, recording: false }.assume_sni_available(true).spawn().ok()
}

fn icon() -> Option<ksni::Icon> {
    let png = glib::Bytes::from_static(include_bytes!("../data/tray.png"));
    let stream = gio::MemoryInputStream::from_bytes(&png);
    let pix = Pixbuf::from_stream(&stream, gio::Cancellable::NONE).ok()?.add_alpha(false, 0, 0, 0).ok()?;
    let (w, h) = (pix.width(), pix.height());
    let bytes = pix.read_pixel_bytes();
    let mut data = Vec::with_capacity((w * h * 4) as usize);
    for line in bytes.chunks(pix.rowstride() as usize) {
        // RGBA para ARGB
        for p in line[..(w * 4) as usize].as_chunks::<4>().0 {
            data.extend([p[3], p[0], p[1], p[2]]);
        }
    }
    Some(ksni::Icon { width: w, height: h, data })
}
