//! Interface em GTK 4 e libadwaita.

mod dates;
mod live;
mod meeting;
mod settings;

use crate::db::Meeting;
use crate::engine::{notify, Check, Diagnostics, Engine, Event};
use crate::tray::{self, Tray};
use adw::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

type Fail = Rc<dyn Fn(&str)>;

#[derive(Clone, Copy, PartialEq)]
enum View {
    Home,
    Settings,
    Meeting(i64),
}

struct Row {
    meeting: Meeting,
    widget: gtk::ListBoxRow,
    name: gtk::Label,
    meta: gtk::Label,
}

pub struct Ui {
    pub engine: Arc<Engine>,
    app: adw::Application,
    window: adw::ApplicationWindow,
    split: adw::NavigationSplitView,
    banner: adw::Banner,
    stack: gtk::Stack,
    record: gtk::Button,
    record_icon: gtk::Image,
    record_label: gtk::Label,
    record_clock: gtk::Label,
    import: gtk::Button,
    search: gtk::SearchEntry,
    list: gtk::ListBox,
    rows: RefCell<Vec<Row>>,
    empty: gtk::Label,
    missing: adw::PreferencesGroup,
    missing_rows: RefCell<Vec<adw::ActionRow>>,
    live: live::Live,
    meeting: Rc<meeting::MeetingPage>,
    settings: Rc<settings::SettingsPage>,
    view: Cell<View>,
    recording: Cell<bool>,
    progress: RefCell<HashMap<i64, u32>>,
    tray: Option<ksni::blocking::Handle<Tray>>,
}

/// Rótulo alinhado à esquerda que quebra linha. Nunca interpreta marcação.
fn text(s: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .label(s)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .css_classes(classes)
        .build()
}

/// Página rolável com o conteúdo centralizado em uma coluna.
fn page(body: &gtk::Box, width: i32) -> gtk::ScrolledWindow {
    body.set_margin_top(24);
    body.set_margin_bottom(36);
    body.set_margin_start(24);
    body.set_margin_end(24);
    let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(body).build();
    gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&clamp).build()
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn status_label(status: &str) -> &'static str {
    match status {
        "recording" => "Gravando",
        "importing" => "Importando",
        "queued" => "Na fila",
        "separating" => "Separando as vozes",
        "transcribing" => "Transcrevendo",
        "summarizing" => "Resumindo",
        "error" => "Precisa de atenção",
        _ => "",
    }
}

fn check_row(c: &Check) -> adw::ActionRow {
    let row = adw::ActionRow::builder().use_markup(false).title(c.name).subtitle(&c.detail).build();
    let state = if c.ok { text("Ok", &["success"]) } else { text("Falta", &["error"]) };
    state.set_wrap(false);
    row.add_suffix(&state);
    row
}

/// Roda algo demorado fora da interface e entrega o resultado de volta nela.
fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T) + 'static) {
    glib::spawn_future_local(async move {
        if let Ok(v) = gio::spawn_blocking(work).await {
            done(v);
        }
    });
}

fn meta(m: &Meeting, percent: Option<&u32>) -> String {
    let time = dates::time_of(m.started_at);
    if m.status == "done" {
        return format!("{time}, {}", dates::minutes(m.duration));
    }
    let percent = percent.map_or(String::new(), |p| format!(" {p}%"));
    format!("{time} · {}{percent}", status_label(&m.status))
}

impl Row {
    fn new(m: Meeting) -> Self {
        let line = |classes: &[&str]| {
            gtk::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(classes)
                .build()
        };
        let (name, meta) = (line(&[]), line(&["caption", "dim-label"]));
        let b = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_top(6).margin_bottom(6).build();
        b.append(&name);
        b.append(&meta);
        Self { meeting: m, widget: gtk::ListBoxRow::builder().child(&b).build(), name, meta }
    }

    fn refresh(&self, percent: Option<&u32>) {
        let m = &self.meeting;
        self.name.set_label(if m.title.is_empty() { "Reunião sem título" } else { &m.title });
        self.meta.set_label(&meta(m, percent));
        let alert = matches!(m.status.as_str(), "error" | "recording");
        self.meta.set_css_classes(&["caption", if alert { "error" } else { "dim-label" }]);
    }
}

impl Ui {
    pub fn new(app: &adw::Application, engine: Arc<Engine>, events: async_channel::Receiver<Event>) -> Rc<Self> {
        let css = gtk::CssProvider::new();
        css.load_from_string(include_str!("style.css"));
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().expect("sem tela"),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        // Barra lateral
        let record_icon = gtk::Image::from_icon_name("media-record-symbolic");
        let record_label = gtk::Label::builder().xalign(0.0).hexpand(true).build();
        let record_clock = gtk::Label::builder().css_classes(["numeric"]).build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&record_icon);
        content.append(&record_label);
        content.append(&record_clock);
        let record = gtk::Button::builder().child(&content).build();
        let search = gtk::SearchEntry::builder().placeholder_text("Buscar nas reuniões").build();
        let top = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(4)
            .margin_bottom(6)
            .build();
        let import = gtk::Button::builder()
            .child(&adw::ButtonContent::builder().icon_name("document-open-symbolic").label("Importar áudio").build())
            .build();
        top.append(&record);
        top.append(&import);
        top.append(&search);

        let list = gtk::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let empty = text("", &["dim-label"]);
        empty.set_margin_start(18);
        empty.set_margin_top(8);
        empty.set_valign(gtk::Align::Start);
        let below = gtk::Box::new(gtk::Orientation::Vertical, 0);
        below.append(&empty);
        below.append(&list);
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&below)
            .build();

        let open_settings = gtk::Button::builder()
            .icon_name("emblem-system-symbolic")
            .tooltip_text("Configurações")
            .build();
        let header = adw::HeaderBar::new();
        header.pack_end(&open_settings);
        let side = adw::ToolbarView::builder().content(&scroller).build();
        side.add_top_bar(&header);
        side.add_top_bar(&top);

        // Conteúdo
        let banner = adw::Banner::builder().use_markup(false).button_label("Fechar").build();
        banner.connect_button_clicked(|b| b.set_revealed(false));
        let b = banner.clone();
        let fail: Fail = Rc::new(move |e| {
            b.set_title(e);
            b.set_revealed(true);
        });

        let missing = adw::PreferencesGroup::builder().title("Falta preparar").visible(false).build();
        let see = gtk::Button::builder().label("Ver configurações").css_classes(["flat"]).build();
        missing.set_header_suffix(Some(&see));
        let home = adw::StatusPage::builder()
            .icon_name("audio-input-microphone-symbolic")
            .title("Pronto para a próxima reunião")
            .description(
                "Comece a gravar quando a chamada abrir. Ao parar, a Ata transcreve e resume aqui mesmo, sem enviar \
                 nada para fora desta máquina. Avise os participantes de que está gravando.",
            )
            .child(&adw::Clamp::builder().maximum_size(560).child(&missing).build())
            .build();

        let live = live::Live::new(&engine);
        let meeting = meeting::MeetingPage::new(&engine, fail.clone());
        let settings = settings::SettingsPage::new();
        let stack = gtk::Stack::builder().vexpand(true).hhomogeneous(false).vhomogeneous(false).build();
        stack.add_named(&home, Some("home"));
        stack.add_named(&live.root, Some("live"));
        stack.add_named(&meeting.root, Some("meeting"));
        stack.add_named(&settings.root, Some("settings"));

        let main = adw::ToolbarView::builder().content(&stack).build();
        main.add_top_bar(&adw::HeaderBar::builder().show_title(false).build());
        main.add_top_bar(&banner);

        let split = adw::NavigationSplitView::builder()
            .sidebar(&adw::NavigationPage::new(&side, "Ata"))
            .content(&adw::NavigationPage::new(&main, "Reunião"))
            .min_sidebar_width(260.0)
            .max_sidebar_width(300.0)
            .build();
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Ata")
            .icon_name("ata")
            .default_width(1080)
            .default_height(720)
            .width_request(600)
            .height_request(480)
            .content(&split)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            880.0,
            adw::LengthUnit::Px,
        ));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);

        let ui = Rc::new(Self {
            tray: tray::spawn(engine.clone()),
            engine,
            app: app.clone(),
            window,
            split,
            banner,
            stack,
            record,
            record_icon,
            record_label,
            record_clock,
            import,
            search,
            list,
            rows: RefCell::default(),
            empty,
            missing,
            missing_rows: RefCell::default(),
            live,
            meeting,
            settings,
            view: Cell::new(View::Home),
            recording: Cell::new(false),
            progress: RefCell::default(),
        });

        let me = ui.clone();
        ui.list.set_header_func(move |row, before| {
            let rows = me.rows.borrow();
            let day = |r: &gtk::ListBoxRow| rows.get(r.index() as usize).map(|r| dates::day_of(r.meeting.started_at));
            let today = day(row);
            if before.and_then(day) == today {
                row.set_header(gtk::Widget::NONE);
            } else {
                let l = text(&today.unwrap_or_default(), &["caption-heading", "dim-label"]);
                l.set_margin_start(8);
                l.set_margin_top(10);
                l.set_margin_bottom(4);
                row.set_header(Some(&l));
            }
        });
        let me = ui.clone();
        ui.list.connect_row_activated(move |_, row| {
            let target = me.rows.borrow().get(row.index() as usize).map(|r| match r.meeting.status.as_str() {
                "recording" => View::Home,
                _ => View::Meeting(r.meeting.id),
            });
            if let Some(v) = target {
                me.go(v);
            }
        });
        let me = ui.clone();
        ui.search.connect_search_changed(move |_| me.refresh_list());
        let me = ui.clone();
        ui.record.connect_clicked(move |_| me.toggle());
        let me = ui.clone();
        ui.import.connect_clicked(move |_| me.choose_file());
        for b in [&open_settings, &see] {
            let me = ui.clone();
            b.connect_clicked(move |_| me.go(View::Settings));
        }
        let me = ui.clone();
        ui.settings.recheck.connect_clicked(move |_| me.check());
        let me = ui.clone();
        ui.settings.save.connect_clicked(move |_| match me.engine.save_settings(&me.settings.values()) {
            Ok(()) => {
                me.settings.show_saved();
                me.check();
            }
            Err(e) => me.fail(&e),
        });

        // Fechar a janela no meio do trabalho só a esconde.
        let me = ui.clone();
        ui.window.connect_close_request(move |w| {
            me.meeting.commit_title();
            me.meeting.stop_playback();
            if me.engine.busy() {
                w.set_visible(false);
                notify("A Ata continua trabalhando", "Abra o app de novo para voltar à janela.");
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });

        let me = ui.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                match event {
                    Event::Changed => {
                        me.progress.borrow_mut().clear();
                        me.refresh();
                    }
                    Event::Progress { id, percent } => me.set_progress(id, percent),
                    Event::PlaybackEnded { token, error } => {
                        me.meeting.playback_ended(token);
                        if let Some(e) = error {
                            me.fail(&e);
                        }
                    }
                    Event::ShowWindow => me.present(),
                    Event::Quit => {
                        me.meeting.commit_title();
                        me.app.quit();
                    }
                }
            }
        });
        ui.show_recording(false);
        ui.refresh();
        // Sem isto o foco inicial cai na lista e seleciona uma reunião que não está aberta
        gtk::prelude::GtkWindowExt::set_focus(&ui.window, Some(&ui.record));
        ui.check();
        ui
    }

    pub fn present(&self) {
        self.window.present();
    }

    fn fail(&self, e: &str) {
        self.banner.set_title(e);
        self.banner.set_revealed(true);
    }

    fn go(self: &Rc<Self>, view: View) {
        self.meeting.commit_title();
        if self.view.replace(view) != view {
            self.meeting.stop_playback();
        }
        self.split.set_show_content(true);
        if view == View::Settings {
            match self.engine.settings() {
                Ok(s) => self.settings.load(&s),
                Err(e) => self.fail(&e),
            }
        }
        if !matches!(view, View::Meeting(_)) {
            self.check();
        }
        self.show_view();
    }

    /// Mostra a tela atual com os dados do banco.
    fn show_view(self: &Rc<Self>) {
        if let View::Meeting(id) = self.view.get() {
            match self.engine.get(id) {
                Ok(Some(m)) => {
                    let percent = self.progress.borrow().get(&id).copied().unwrap_or(0);
                    self.meeting.show(&m, percent);
                }
                Ok(None) => self.view.set(View::Home), // excluída
                Err(e) => self.fail(&e),
            }
        }
        self.stack.set_visible_child_name(match self.view.get() {
            View::Home if self.recording.get() => "live",
            View::Home => "home",
            View::Settings => "settings",
            View::Meeting(_) => "meeting",
        });
        self.select_row();
    }

    fn select_row(&self) {
        let rows = self.rows.borrow();
        let current = rows.iter().find(|r| match self.view.get() {
            View::Meeting(id) => r.meeting.id == id,
            View::Home => r.meeting.status == "recording",
            View::Settings => false,
        });
        self.list.select_row(current.map(|r| &r.widget));
    }

    fn refresh(self: &Rc<Self>) {
        let recording = self.engine.recording_status().is_some();
        if self.recording.replace(recording) != recording {
            self.show_recording(recording);
            if recording {
                self.tick();
                let me = self.clone();
                glib::timeout_add_local(Duration::from_millis(120), move || me.tick());
            }
        }
        self.refresh_list();
        self.show_view();
    }

    fn show_recording(&self, on: bool) {
        self.record_icon.set_icon_name(Some(if on { "media-playback-stop-symbolic" } else { "media-record-symbolic" }));
        self.record_label.set_label(if on { "Parar gravação" } else { "Gravar reunião" });
        self.record_clock.set_visible(on);
        self.record.set_css_classes(&[if on { "destructive-action" } else { "suggested-action" }]);
        if let Some(t) = &self.tray {
            t.update(|t| t.recording = on);
        }
    }

    fn tick(&self) -> glib::ControlFlow {
        match self.engine.recording_status() {
            Some(r) if self.recording.get() => {
                self.record_clock.set_label(&dates::clock(r.elapsed));
                self.live.update(&r);
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Break,
        }
    }

    fn refresh_list(&self) {
        let query = self.search.text();
        let meetings = match self.engine.list(&query) {
            Ok(m) => m,
            Err(e) => return self.fail(&e),
        };
        self.empty.set_visible(meetings.is_empty());
        self.empty.set_label(if query.is_empty() { "Suas reuniões aparecem aqui." } else { "Nada encontrado." });

        // Com a mesma lista, só atualiza os textos: não perde foco nem rolagem.
        let same = self.rows.borrow().iter().map(|r| r.meeting.id).eq(meetings.iter().map(|m| m.id));
        if same {
            for (r, m) in self.rows.borrow_mut().iter_mut().zip(meetings) {
                r.meeting = m;
            }
        } else {
            self.list.remove_all();
            let rows: Vec<Row> = meetings.into_iter().map(Row::new).collect();
            let widgets: Vec<_> = rows.iter().map(|r| r.widget.clone()).collect();
            self.rows.replace(rows);
            widgets.iter().for_each(|w| self.list.append(w));
        }
        let progress = self.progress.borrow();
        self.rows.borrow().iter().for_each(|r| r.refresh(progress.get(&r.meeting.id)));
        self.list.invalidate_headers();
        self.select_row();
    }

    fn set_progress(&self, id: i64, percent: u32) {
        self.progress.borrow_mut().insert(id, percent);
        if let Some(r) = self.rows.borrow().iter().find(|r| r.meeting.id == id) {
            r.refresh(Some(&percent));
            if self.view.get() == View::Meeting(id) {
                self.meeting.set_progress(&r.meeting.status, percent);
            }
        }
    }

    fn toggle(self: &Rc<Self>) {
        self.banner.set_revealed(false);
        self.record.set_sensitive(false);
        let stopping = self.recording.get();
        let (engine, me) = (self.engine.clone(), self.clone());
        background(
            move || if stopping { engine.stop() } else { engine.start().map(|_| None) },
            move |result| {
                me.record.set_sensitive(true);
                match result {
                    Ok(Some(id)) => me.go(View::Meeting(id)),
                    Ok(None) => me.go(View::Home),
                    Err(e) => me.fail(&e),
                }
            },
        );
    }

    fn choose_file(self: &Rc<Self>) {
        self.banner.set_revealed(false);
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Áudio e vídeo"));
        filter.add_mime_type("audio/*");
        filter.add_mime_type("video/*");
        let dialog = gtk::FileDialog::builder().title("Importar áudio").modal(true).default_filter(&filter).build();
        let me = self.clone();
        dialog.open(Some(&self.window), gio::Cancellable::NONE, move |chosen| {
            match chosen.map(|f| f.path()) {
                Ok(Some(path)) => me.import_file(path),
                Ok(None) => me.fail("Só dá para importar arquivos desta máquina."),
                Err(e) if e.matches(gtk::DialogError::Dismissed) => {}
                Err(e) => me.fail(&format!("Não consegui abrir o seletor de arquivos: {e}")),
            }
        });
    }

    fn import_file(self: &Rc<Self>, path: PathBuf) {
        self.import.set_sensitive(false);
        let (engine, me) = (self.engine.clone(), self.clone());
        background(move || engine.import(&path), move |result| {
            me.import.set_sensitive(true);
            match result {
                Ok(id) => me.go(View::Meeting(id)),
                Err(e) => me.fail(&e),
            }
        });
    }

    /// Confere o que está instalado, em segundo plano.
    fn check(self: &Rc<Self>) {
        let (engine, me) = (self.engine.clone(), self.clone());
        background(move || engine.diagnostics(), move |d| match d {
            Ok(d) => me.show_diagnostics(&d),
            Err(e) => me.fail(&e),
        });
    }

    fn show_diagnostics(&self, d: &Diagnostics) {
        self.settings.set_diagnostics(d);
        for r in self.missing_rows.take() {
            self.missing.remove(&r);
        }
        let rows: Vec<_> = d.checks.iter().filter(|c| !c.ok).map(check_row).collect();
        rows.iter().for_each(|r| self.missing.add(r));
        self.missing.set_visible(!rows.is_empty());
        self.missing_rows.replace(rows);
    }
}
