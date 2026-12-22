//! Tela mostrada durante a gravação.

use super::{dates::clock, text};
use crate::engine::{Engine, RecordingStatus};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

const HISTORY: usize = 72;
const HEARD: f32 = 0.004;

struct Meter {
    area: gtk::DrawingArea,
    hint: gtk::Label,
    values: Rc<RefCell<VecDeque<f32>>>,
    last_heard: Cell<f64>,
}

impl Meter {
    fn new(parent: &gtk::Box, name: &str) -> Self {
        let values: Rc<RefCell<VecDeque<f32>>> = Rc::default();
        let area = gtk::DrawingArea::builder().content_height(44).hexpand(true).css_classes(["accent"]).build();
        let v = values.clone();
        area.set_draw_func(move |area, cr, w, h| {
            let (step, h) = (w as f64 / HISTORY as f64, h as f64);
            let c = area.color();
            cr.set_source_rgba(c.red().into(), c.green().into(), c.blue().into(), c.alpha().into());
            cr.set_line_width(step * 0.6);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            let v = v.borrow();
            for (i, level) in v.iter().enumerate() {
                let x = (HISTORY - v.len() + i) as f64 * step + step / 2.0;
                // Raiz quadrada: a fala normal ocupa boa parte da altura
                let half = (level.sqrt() * 1.3).min(1.0) as f64 * (h - step) / 2.0;
                cr.move_to(x, h / 2.0 - half);
                cr.line_to(x, h / 2.0 + half.max(0.1));
            }
            let _ = cr.stroke();
        });
        let label = gtk::Label::builder().label(name).xalign(0.0).width_request(64).build();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.append(&label);
        line.append(&area);
        // Altura fixa: o aviso aparece e some sem mexer no resto
        let hint = text("", &["dim-label", "caption"]);
        hint.set_margin_start(76);
        hint.set_height_request(20);
        parent.append(&line);
        parent.append(&hint);
        Self { area, hint, values, last_heard: Cell::new(0.0) }
    }

    fn reset(&self) {
        self.values.borrow_mut().clear();
        self.last_heard.set(0.0);
    }

    fn push(&self, level: f32, elapsed: f64, muted: bool) {
        let mut v = self.values.borrow_mut();
        v.push_back(level);
        if v.len() > HISTORY {
            v.pop_front();
        }
        drop(v);
        if level > HEARD {
            self.last_heard.set(elapsed);
        }
        self.hint.set_label(if muted {
            "Microfone pausado"
        } else if elapsed - self.last_heard.get() > 15.0 {
            "Sem som há mais de 15 s"
        } else {
            ""
        });
        self.area.queue_draw();
    }
}

pub struct Live {
    pub root: gtk::ScrolledWindow,
    meeting: Cell<i64>,
    timer: gtk::Label,
    mic: Meter,
    system: Meter,
    mute: gtk::Button,
    error: gtk::Label,
}

impl Live {
    pub fn new(engine: &Arc<Engine>) -> Self {
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .valign(gtk::Align::Center)
            .spacing(6)
            .build();
        let timer = text("00:00", &["timer", "numeric"]);
        timer.set_margin_bottom(24);
        body.append(&timer);
        let mic = Meter::new(&body, "Você");
        let system = Meter::new(&body, "Outros");
        let mute = gtk::Button::builder().halign(gtk::Align::Start).margin_top(8).build();
        let e = engine.clone();
        mute.connect_clicked(move |_| e.toggle_mic());
        body.append(&mute);
        body.append(&text(
            "Ficar no mudo no Meet não pausa a gravação daqui: use o botão acima para falar em particular.",
            &["dim-label", "caption"],
        ));
        let error = text("", &["error"]);
        body.append(&error);
        Self { root: super::page(&body, 560), meeting: Cell::new(0), timer, mic, system, mute, error }
    }

    pub fn update(&self, r: &RecordingStatus) {
        if self.meeting.replace(r.meeting_id) != r.meeting_id {
            self.mic.reset();
            self.system.reset();
        }
        self.timer.set_label(&clock(r.elapsed));
        self.mic.push(r.mic, r.elapsed, r.mic_muted);
        self.system.push(r.system, r.elapsed, false);
        self.mute.set_label(if r.mic_muted { "Voltar a gravar meu microfone" } else { "Pausar meu microfone" });
        self.error.set_label(r.error.as_deref().unwrap_or(""));
        self.error.set_visible(r.error.is_some());
    }
}
