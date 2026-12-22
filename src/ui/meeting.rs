//! Tela de uma reunião: ata, transcrição e ações.

mod transcript;

use super::{clear, dates, page, status_label, text, Fail};
use crate::db::MeetingDetail;
use crate::engine::Engine;
use crate::summarize::Summary;
use crate::transcribe::Segment;
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

pub struct MeetingPage {
    pub root: gtk::Box,
    scroller: gtk::ScrolledWindow,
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
    lines: RefCell<Vec<transcript::Line>>,
    /// Fala tocando agora: posição e número da reprodução
    playing: Cell<Option<(usize, u64)>>,
    shown_summary: RefCell<Option<Summary>>,
    shown_segments: RefCell<Vec<Segment>>,
    actions: gtk::Box,
    redo_summary: gio::SimpleAction,
    redo_transcript: gio::SimpleAction,
    exported: gtk::Label,
    has_audio: Cell<bool>,
}

fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

impl MeetingPage {
    pub fn new(engine: &Arc<Engine>, fail: Fail) -> Rc<Self> {
        // Título, abas e ações ficam fixos; só o conteúdo rola
        let top = vbox(8);
        top.set_margin_top(12);
        top.set_margin_bottom(8);
        top.set_margin_start(24);
        top.set_margin_end(24);
        let body = vbox(12);
        let title = gtk::Entry::builder()
            .placeholder_text("Reunião sem título")
            .css_classes(["meeting-title", "flat"])
            .build();
        title.update_property(&[gtk::accessible::Property::Label("Título da reunião")]);
        let date = text("", &["dim-label"]);
        top.append(&title);
        top.append(&date);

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
        let transcript = vbox(10);
        let tabs = adw::ViewStack::builder().vhomogeneous(false).build();
        tabs.add_titled_with_icon(&summary, Some("summary"), "Ata", "view-list-symbolic");
        tabs.add_titled_with_icon(&transcript, Some("transcript"), "Transcrição", "format-justify-left-symbolic");
        let switcher = adw::ViewSwitcher::builder()
            .stack(&tabs)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .halign(gtk::Align::Start)
            .build();
        body.append(&tabs);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::End);
        actions.set_hexpand(true);
        let export = gtk::Button::builder().label("Exportar").tooltip_text("Exportar em Markdown").build();
        let redo = gio::Menu::new();
        redo.append(Some("Refazer resumo"), Some("meeting.redo-summary"));
        redo.append(Some("Transcrever de novo"), Some("meeting.redo-transcript"));
        let remove = gio::Menu::new();
        remove.append(Some("Excluir…"), Some("meeting.delete"));
        let menu = gio::Menu::new();
        menu.append_section(None, &redo);
        menu.append_section(None, &remove);
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Mais ações")
            .menu_model(&menu)
            .css_classes(["flat"])
            .build();
        actions.append(&export);
        actions.append(&more);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        bar.append(&switcher);
        bar.append(&actions);
        top.append(&bar);
        let exported = text("", &["dim-label", "caption"]);
        exported.set_selectable(true);
        top.append(&exported);

        let redo_summary = gio::SimpleAction::new("redo-summary", None);
        let redo_transcript = gio::SimpleAction::new("redo-transcript", None);
        let delete = gio::SimpleAction::new("delete", None);
        let group = gio::SimpleActionGroup::new();
        [&redo_summary, &redo_transcript, &delete].into_iter().for_each(|a| group.add_action(a));
        let scroller = page(&body, 700);
        body.set_margin_top(12);
        scroller.set_vexpand(true);
        let root = vbox(0);
        root.insert_action_group("meeting", Some(&group));
        root.append(&adw::Clamp::builder().maximum_size(700).tightening_threshold(700).child(&top).build());
        root.append(&scroller);

        let this = Rc::new(Self {
            root,
            scroller,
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
            lines: RefCell::default(),
            playing: Cell::new(None),
            shown_summary: RefCell::default(),
            shown_segments: RefCell::default(),
            actions,
            redo_summary,
            redo_transcript,
            exported,
            has_audio: Cell::new(false),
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
        this.redo_summary.connect_activate(move |_, _| me.check(me.engine.reprocess(me.id.get(), false)));
        let me = this.clone();
        this.redo_transcript.connect_activate(move |_, _| me.check(me.engine.reprocess(me.id.get(), true)));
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
        delete.connect_activate(move |_, _| me.confirm_delete());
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
        dialog.connect_response(Some("delete"), move |_, _| {
            me.stop_playback();
            me.check(me.engine.delete(id));
        });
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
            self.scroller.vadjustment().set_value(0.0);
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
        self.redo_summary.set_enabled(!m.segments.is_empty());
        self.redo_transcript.set_enabled(meeting.has_audio);

        if switched || *self.shown_summary.borrow() != m.summary {
            self.shown_summary.replace(m.summary.clone());
            self.fill_summary(m.summary.as_ref());
        }
        // O áudio pode ter sido apagado desde a última vez
        let same_audio = self.has_audio.replace(meeting.has_audio) == meeting.has_audio;
        if switched || !same_audio || *self.shown_segments.borrow() != m.segments {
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
