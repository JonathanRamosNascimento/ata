//! Tela de uma reunião: ata, transcrição e ações.

use super::{clear, dates, page, status_label, text, Fail};
use crate::db::MeetingDetail;
use crate::engine::Engine;
use crate::summarize::{turns, Summary};
use crate::transcribe::Segment;
use adw::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

pub struct MeetingPage {
    pub root: gtk::ScrolledWindow,
    engine: Arc<Engine>,
    fail: Fail,
    id: Cell<i64>,
    /// Título como está no banco, para saber se a pessoa editou
    saved_title: RefCell<String>,
    title: gtk::Entry,
    date: gtk::Label,
    progress_box: gtk::Box,
    progress_label: gtk::Label,
    progress: gtk::ProgressBar,
    error_box: gtk::Box,
    error: gtk::Label,
    tabs: adw::ViewStack,
    switcher: adw::ViewSwitcher,
    summary: gtk::Box,
    transcript: gtk::Box,
    shown_summary: RefCell<Option<Summary>>,
    shown_segments: RefCell<Vec<Segment>>,
    actions: gtk::Box,
    redo_summary: gtk::Button,
    redo_transcript: gtk::Button,
    exported: gtk::Label,
}

fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

impl MeetingPage {
    pub fn new(engine: &Arc<Engine>, fail: Fail) -> Rc<Self> {
        let body = vbox(12);
        let title = gtk::Entry::builder()
            .placeholder_text("Reunião sem título")
            .css_classes(["meeting-title", "flat"])
            .build();
        title.update_property(&[gtk::accessible::Property::Label("Título da reunião")]);
        let date = text("", &["dim-label"]);
        body.append(&title);
        body.append(&date);

        let progress_box = vbox(8);
        let progress_label = text("", &[]);
        let progress = gtk::ProgressBar::new();
        progress_box.append(&progress_label);
        progress_box.append(&progress);
        body.append(&progress_box);

        let error_box = vbox(8);
        let error = text("", &["error"]);
        error.set_selectable(true);
        let retry = gtk::Button::builder().label("Tentar de novo").halign(gtk::Align::Start).build();
        error_box.append(&error);
        error_box.append(&retry);
        body.append(&error_box);

        let summary = vbox(8);
        let transcript = vbox(16);
        let tabs = adw::ViewStack::builder().vhomogeneous(false).build();
        tabs.add_titled_with_icon(&summary, Some("summary"), "Ata", "view-list-symbolic");
        tabs.add_titled_with_icon(&transcript, Some("transcript"), "Transcrição", "format-justify-left-symbolic");
        let switcher = adw::ViewSwitcher::builder()
            .stack(&tabs)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .halign(gtk::Align::Start)
            .build();
        body.append(&switcher);
        body.append(&tabs);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_margin_top(24);
        let button = |label: &str, class: &str| {
            let b = gtk::Button::with_label(label);
            if !class.is_empty() {
                b.add_css_class(class);
            }
            actions.append(&b);
            b
        };
        let export = button("Exportar em Markdown", "");
        let redo_summary = button("Refazer resumo", "flat");
        let redo_transcript = button("Transcrever de novo", "flat");
        let delete = button("Excluir", "flat");
        delete.add_css_class("error");
        body.append(&actions);
        let exported = text("", &["dim-label", "caption"]);
        exported.set_selectable(true);
        body.append(&exported);

        let this = Rc::new(Self {
            root: page(&body, 700),
            engine: engine.clone(),
            fail,
            id: Cell::new(0),
            saved_title: RefCell::default(),
            title,
            date,
            progress_box,
            progress_label,
            progress,
            error_box,
            error,
            tabs,
            switcher,
            summary,
            transcript,
            shown_summary: RefCell::default(),
            shown_segments: RefCell::default(),
            actions,
            redo_summary,
            redo_transcript,
            exported,
        });

        let me = this.clone();
        this.title.connect_activate(move |_| me.commit_title());
        let me = this.clone();
        let focus = gtk::EventControllerFocus::new();
        focus.connect_leave(move |_| me.commit_title());
        this.title.add_controller(focus);

        let me = this.clone();
        retry.connect_clicked(move |_| {
            let no_text = me.shown_segments.borrow().is_empty();
            me.check(me.engine.reprocess(me.id.get(), no_text));
        });
        let me = this.clone();
        this.redo_summary.connect_clicked(move |_| me.check(me.engine.reprocess(me.id.get(), false)));
        let me = this.clone();
        this.redo_transcript.connect_clicked(move |_| me.check(me.engine.reprocess(me.id.get(), true)));
        let me = this.clone();
        export.connect_clicked(move |_| {
            me.commit_title();
            let docs = glib::user_special_dir(glib::UserDirectory::Documents)
                .unwrap_or_else(glib::home_dir);
            match me.engine.export(me.id.get(), &docs) {
                Ok(p) => {
                    me.exported.set_label(&format!("Salvo em {}", p.display()));
                    me.exported.set_visible(true);
                }
                Err(e) => (me.fail)(&e),
            }
        });
        let me = this.clone();
        delete.connect_clicked(move |_| me.confirm_delete());
        this
    }

    fn check(&self, result: Result<(), String>) {
        if let Err(e) = result {
            (self.fail)(&e);
        }
    }

    fn confirm_delete(self: &Rc<Self>) {
        let dialog = adw::AlertDialog::new(
            Some("Excluir esta reunião?"),
            Some("O áudio, a transcrição e a ata serão apagados. Não dá para desfazer."),
        );
        dialog.add_responses(&[("cancel", "Cancelar"), ("delete", "Excluir")]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let (me, id) = (self.clone(), self.id.get());
        dialog.connect_response(Some("delete"), move |_, _| me.check(me.engine.delete(id)));
        dialog.present(Some(&self.root));
    }

    /// Salva o título se foi editado. Chamar antes de trocar de reunião.
    pub fn commit_title(&self) {
        let title = self.title.text().trim().to_string();
        if self.id.get() != 0 && title != *self.saved_title.borrow() {
            self.saved_title.replace(title.clone());
            self.check(self.engine.rename(self.id.get(), &title));
        }
    }

    pub fn show(self: &Rc<Self>, m: &MeetingDetail, percent: u32) {
        let meeting = &m.meeting;
        let switched = self.id.replace(meeting.id) != meeting.id;
        // Não atropela um título sendo digitado
        if switched || self.title.text() == *self.saved_title.borrow() {
            self.saved_title.replace(meeting.title.clone());
            if self.title.text() != meeting.title {
                self.title.set_text(&meeting.title);
            }
        }
        self.date.set_label(&format!("{}, {}", dates::full(meeting.started_at), dates::minutes(meeting.duration)));
        if switched {
            self.exported.set_visible(false);
            self.tabs.set_visible_child_name("summary");
            self.root.vadjustment().set_value(0.0);
        }

        let idle = meeting.idle();
        self.progress_box.set_visible(!idle);
        self.set_progress(&meeting.status, percent);
        self.error_box.set_visible(meeting.status == "error");
        self.error.set_label(meeting.error.as_deref().unwrap_or(""));
        let has_content = !m.segments.is_empty() || m.summary.is_some();
        self.switcher.set_visible(has_content);
        self.tabs.set_visible(has_content);
        self.actions.set_visible(idle);
        self.redo_summary.set_visible(!m.segments.is_empty());
        self.redo_transcript.set_visible(meeting.has_audio);

        if switched || *self.shown_summary.borrow() != m.summary {
            self.shown_summary.replace(m.summary.clone());
            self.fill_summary(m.summary.as_ref());
        }
        if switched || *self.shown_segments.borrow() != m.segments {
            self.shown_segments.replace(m.segments.clone());
            self.fill_transcript(&m.segments);
        }
    }

    pub fn set_progress(&self, status: &str, percent: u32) {
        let label = status_label(status);
        if percent > 0 {
            self.progress_label.set_label(&format!("{label} {percent}%"));
        } else {
            self.progress_label.set_label(label);
        }
        self.progress.set_fraction(percent as f64 / 100.0);
    }

    fn fill_summary(self: &Rc<Self>, summary: Option<&Summary>) {
        let b = &self.summary;
        clear(b);
        let Some(s) = summary else {
            b.append(&text("Esta reunião ainda não tem ata.", &["dim-label"]));
            return;
        };
        b.append(&selectable(&s.resumo, &["lead"]));
        if !s.tarefas.is_empty() {
            heading(b, "Tarefas");
        }
        for (i, t) in s.tarefas.iter().enumerate() {
            let label = text(&t.descricao, &[]);
            let style = |label: &gtk::Label, done: bool| {
                if done {
                    label.add_css_class("task-done");
                } else {
                    label.remove_css_class("task-done");
                }
            };
            style(&label, t.feita);
            let check = gtk::CheckButton::builder().active(t.feita).child(&label).hexpand(true).build();
            let me = self.clone();
            check.connect_toggled(move |c| {
                let done = c.is_active();
                style(&label, done);
                if let Some(t) = me.shown_summary.borrow_mut().as_mut().and_then(|s| s.tarefas.get_mut(i)) {
                    t.feita = done;
                }
                me.check(me.engine.set_task_done(me.id.get(), i, done));
            });
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 16);
            line.append(&check);
            let extra: Vec<&str> =
                [&t.responsavel, &t.prazo].into_iter().flatten().map(String::as_str).filter(|v| !v.is_empty()).collect();
            if !extra.is_empty() {
                let extra = text(&extra.join(", "), &["dim-label", "caption"]);
                extra.set_max_width_chars(28);
                line.append(&extra);
            }
            b.append(&line);
        }
        list(b, "Decisões", &s.decisoes);
        if !s.topicos.is_empty() {
            heading(b, "Assuntos");
        }
        for t in &s.topicos {
            b.append(&selectable(&t.titulo, &["heading"]));
            t.pontos.iter().for_each(|p| bullet(b, p));
        }
        list(b, "Em aberto", &s.duvidas);
    }

    fn fill_transcript(&self, segments: &[Segment]) {
        clear(&self.transcript);
        for t in turns(segments) {
            let time = text(&dates::clock(t.start_ms as f64 / 1000.0), &["dim-label", "numeric", "caption"]);
            time.set_width_request(56);
            time.set_valign(gtk::Align::Start);
            time.set_margin_top(2);
            let speech = vbox(2);
            speech.set_hexpand(true);
            match t.speaker.as_str() {
                "me" => speech.append(&text("Você", &["heading", "accent"])),
                "others" => speech.append(&text("Outros", &["heading"])),
                _ => {}
            }
            speech.append(&selectable(&t.text, &[]));
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            line.append(&time);
            line.append(&speech);
            self.transcript.append(&line);
        }
    }
}

fn selectable(s: &str, classes: &[&str]) -> gtk::Label {
    let l = text(s, classes);
    l.set_selectable(true);
    l
}

fn heading(parent: &gtk::Box, s: &str) {
    let l = text(s, &["title-4"]);
    l.set_margin_top(20);
    parent.append(&l);
}

fn bullet(parent: &gtk::Box, s: &str) {
    let line = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    line.append(&gtk::Label::builder().label("•").valign(gtk::Align::Start).margin_start(4).build());
    line.append(&selectable(s, &[]));
    parent.append(&line);
}

fn list(parent: &gtk::Box, title: &str, items: &[String]) {
    if !items.is_empty() {
        heading(parent, title);
        items.iter().for_each(|i| bullet(parent, i));
    }
}
