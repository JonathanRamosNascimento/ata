//! Tela de configurações.

use super::check_row;
use crate::engine::Diagnostics;
use crate::settings::Settings;
use adw::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

const LANGUAGES: [(&str, &str); 4] = [("pt", "Português"), ("en", "Inglês"), ("es", "Espanhol"), ("auto", "Detectar")];
const CONTEXTS: [(u32, &str); 4] = [
    (4096, "4 mil tokens, placa com pouca memória"),
    (8192, "8 mil tokens"),
    (16384, "16 mil tokens, resumo melhor de reunião longa"),
    (32768, "32 mil tokens, exige bastante memória"),
];

pub struct SettingsPage {
    pub root: adw::PreferencesPage,
    checks: adw::PreferencesGroup,
    check_rows: RefCell<Vec<adw::ActionRow>>,
    pub recheck: gtk::Button,
    language: adw::ComboRow,
    vocabulary: adw::EntryRow,
    whisper_model: adw::EntryRow,
    delete_audio: adw::SwitchRow,
    ollama_model: adw::ComboRow,
    models: RefCell<Vec<String>>,
    context: adw::ComboRow,
    ollama_url: adw::EntryRow,
    pub save: gtk::Button,
    saved: gtk::Label,
}

fn combo(title: &str, options: &[&str]) -> adw::ComboRow {
    adw::ComboRow::builder().title(title).model(&gtk::StringList::new(options)).build()
}

impl SettingsPage {
    pub fn new() -> Rc<Self> {
        let recheck = gtk::Button::builder().label("Verificar de novo").valign(gtk::Align::Center).build();
        let checks = adw::PreferencesGroup::builder().title("Situação").header_suffix(&recheck).build();

        let language = combo("Idioma das reuniões", &LANGUAGES.map(|l| l.1));
        let vocabulary = adw::EntryRow::builder().title("Nomes e siglas que aparecem nas reuniões").build();
        let whisper_model = adw::EntryRow::builder().title("Arquivo do modelo Whisper").build();
        let delete_audio = adw::SwitchRow::builder().title("Apagar o áudio depois de transcrever").build();
        let transcription = adw::PreferencesGroup::builder().title("Transcrição").build();
        transcription.add(&language);
        transcription.add(&vocabulary);
        transcription.add(&whisper_model);
        transcription.add(&delete_audio);

        let ollama_model = combo("Modelo do Ollama", &[]);
        let context = combo("Contexto", &CONTEXTS.map(|c| c.1));
        let ollama_url = adw::EntryRow::builder().title("Endereço do Ollama (só aceita esta máquina)").build();
        let summary = adw::PreferencesGroup::builder().title("Resumo").build();
        summary.add(&ollama_model);
        summary.add(&context);
        summary.add(&ollama_url);

        let save = gtk::Button::builder().label("Salvar").css_classes(["suggested-action", "pill"]).build();
        let saved = gtk::Label::builder().label("Salvo").css_classes(["dim-label"]).visible(false).build();
        let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        line.append(&save);
        line.append(&saved);
        let footer = adw::PreferencesGroup::new();
        footer.add(&line);

        let root = adw::PreferencesPage::new();
        for g in [&checks, &transcription, &summary, &footer] {
            root.add(g);
        }

        // Qualquer alteração invalida o aviso de "Salvo"
        for row in [&vocabulary, &whisper_model, &ollama_url] {
            let s = saved.clone();
            row.connect_changed(move |_| s.set_visible(false));
        }
        for row in [&language, &ollama_model, &context] {
            let s = saved.clone();
            row.connect_selected_notify(move |_| s.set_visible(false));
        }
        let s = saved.clone();
        delete_audio.connect_active_notify(move |_| s.set_visible(false));

        Rc::new(Self {
            root,
            checks,
            check_rows: RefCell::default(),
            recheck,
            language,
            vocabulary,
            whisper_model,
            delete_audio,
            ollama_model,
            models: RefCell::default(),
            context,
            ollama_url,
            save,
            saved,
        })
    }

    pub fn load(&self, s: &Settings) {
        let position = LANGUAGES.iter().position(|l| l.0 == s.language).unwrap_or(0);
        self.language.set_selected(position as u32);
        self.vocabulary.set_text(&s.vocabulary);
        self.whisper_model.set_text(&s.whisper_model);
        self.delete_audio.set_active(s.delete_audio);
        let position = CONTEXTS.iter().position(|c| c.0 == s.context_tokens).unwrap_or(1);
        self.context.set_selected(position as u32);
        self.ollama_url.set_text(&s.ollama_url);
        let installed = self.models.borrow().clone();
        self.set_models(&s.ollama_model, &installed);
        self.saved.set_visible(false);
    }

    pub fn values(&self) -> Settings {
        Settings {
            whisper_model: self.whisper_model.text().trim().into(),
            language: LANGUAGES[self.language.selected() as usize].0.into(),
            vocabulary: self.vocabulary.text().into(),
            ollama_url: self.ollama_url.text().trim().into(),
            ollama_model: self.model(),
            context_tokens: CONTEXTS[self.context.selected() as usize].0,
            delete_audio: self.delete_audio.is_active(),
        }
    }

    pub fn show_saved(&self) {
        self.saved.set_visible(true);
    }

    fn model(&self) -> String {
        self.models.borrow().get(self.ollama_model.selected() as usize).cloned().unwrap_or_default()
    }

    /// Lista os modelos instalados, mantendo na lista o escolhido mesmo que falte.
    fn set_models(&self, chosen: &str, installed: &[String]) {
        let mut models = installed.to_vec();
        if !chosen.is_empty() && !models.iter().any(|m| m == chosen) {
            models.insert(0, chosen.into());
        }
        if *self.models.borrow() != models {
            let names: Vec<&str> = models.iter().map(String::as_str).collect();
            self.ollama_model.set_model(Some(&gtk::StringList::new(&names)));
        }
        let position = models.iter().position(|m| m == chosen).unwrap_or(0);
        self.models.replace(models);
        self.ollama_model.set_selected(position as u32);
    }

    pub fn set_diagnostics(&self, d: &Diagnostics) {
        for r in self.check_rows.take() {
            self.checks.remove(&r);
        }
        let rows: Vec<_> = d.checks.iter().map(check_row).collect();
        rows.iter().for_each(|r| self.checks.add(r));
        self.check_rows.replace(rows);
        self.set_models(&self.model(), &d.models);
    }
}
