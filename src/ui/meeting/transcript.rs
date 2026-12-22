//! Aba da transcrição: ouvir cada fala e dizer de quem ela é.

use super::{selectable, vbox, MeetingPage};
use crate::transcribe::{Segment, ME};
use crate::ui::{clear, dates, text};
use adw::prelude::*;
use std::rc::Rc;

/// Sugestões mostradas ao nomear uma fala
const MAX_SUGGESTIONS: usize = 8;

pub struct Line {
    name: gtk::Button,
    icon: gtk::Image,
}

/// A quais falas o nome se aplica
#[derive(Clone, Copy)]
enum Scope {
    One,
    Following,
    All,
}

fn affected(segments: &[Segment], index: usize, scope: Scope) -> Vec<usize> {
    let Some(target) = segments.get(index) else { return vec![] };
    let same = |i: &usize| segments[*i].same_person(target);
    match scope {
        Scope::One => vec![index],
        Scope::Following => (index..segments.len()).take_while(same).collect(),
        Scope::All => (0..segments.len()).filter(same).collect(),
    }
}

fn style_name(button: &gtk::Button, s: &Segment) {
    let who = s.who();
    button.set_label(if who.is_empty() { "Quem falou?" } else { &who });
    let tone = match who.as_ref() {
        ME => "accent",
        "" => "dim-label",
        _ => "heading",
    };
    button.set_css_classes(&["flat", "heading", "speech-name", tone]);
}

impl MeetingPage {
    pub(super) fn fill_transcript(self: &Rc<Self>, segments: &[Segment]) {
        self.stop_playback();
        clear(&self.transcript);
        let audio = segments.iter().any(|s| self.engine.can_play(self.id.get(), s));
        if !segments.is_empty() {
            self.transcript.append(&text(
                if audio {
                    "Clique em uma fala para ouvir e no nome para dizer quem falou. Depois, use Refazer resumo para \
                     levar os nomes à ata."
                } else {
                    "Clique no nome para dizer quem falou. O áudio desta reunião já foi apagado."
                },
                &["dim-label", "caption"],
            ));
        }
        let lines = segments.iter().enumerate().map(|(i, s)| self.line(i, s, audio)).collect();
        self.lines.replace(lines);
    }

    fn line(self: &Rc<Self>, index: usize, s: &Segment, audio: bool) -> Line {
        let icon = gtk::Image::from_icon_name("media-playback-start-symbolic");
        icon.set_visible(audio);
        let time = gtk::Label::builder()
            .label(dates::clock(s.start_ms as f64 / 1000.0))
            .css_classes(["numeric", "caption"])
            .build();
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        content.append(&icon);
        content.append(&time);
        let play = gtk::Button::builder()
            .child(&content)
            .css_classes(["flat", "dim-label", "speech-play"])
            .valign(gtk::Align::Start)
            .width_request(84)
            .sensitive(audio)
            .tooltip_text("Ouvir esta fala")
            .build();
        let me = self.clone();
        play.connect_clicked(move |_| me.toggle_playback(index));

        let name = gtk::Button::builder().halign(gtk::Align::Start).tooltip_text("Dizer quem falou").build();
        style_name(&name, s);
        let me = self.clone();
        name.connect_clicked(move |b| me.ask_name(b, index));

        let speech = selectable(&s.text, &[]);
        if audio {
            // O rótulo selecionável toma o clique para si; aqui só se observa o evento
            let click = gtk::EventControllerLegacy::new();
            click.set_propagation_phase(gtk::PropagationPhase::Capture);
            let (me, label) = (self.clone(), speech.clone());
            click.connect_event(move |_, event| {
                let released = event.event_type() == gtk::gdk::EventType::ButtonRelease
                    && event.downcast_ref::<gtk::gdk::ButtonEvent>().is_some_and(|b| b.button() == 1);
                // Arrastar para selecionar e copiar não toca
                if released && label.selection_bounds().is_none() {
                    me.toggle_playback(index);
                }
                gtk::glib::Propagation::Proceed
            });
            speech.add_controller(click);
        }

        let body = vbox(0);
        body.set_hexpand(true);
        body.append(&name);
        body.append(&speech);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row.append(&play);
        row.append(&body);
        self.transcript.append(&row);
        Line { name, icon }
    }

    fn set_playing(&self, playing: Option<(usize, u64)>) {
        let old = self.playing.replace(playing);
        let lines = self.lines.borrow();
        let mark = |p: Option<(usize, u64)>, icon: &str| {
            if let Some(l) = p.and_then(|(i, _)| lines.get(i)) {
                l.icon.set_icon_name(Some(icon));
            }
        };
        mark(old, "media-playback-start-symbolic");
        mark(playing, "media-playback-stop-symbolic");
    }

    fn toggle_playback(&self, index: usize) {
        if self.playing.get().is_some_and(|(i, _)| i == index) {
            return self.stop_playback();
        }
        if let Some(s) = self.shown_segments.borrow().get(index) {
            self.set_playing(Some((index, self.engine.play(self.id.get(), s))));
        }
    }

    pub fn stop_playback(&self) {
        if self.playing.get().is_some() {
            self.engine.stop_playback();
            self.set_playing(None);
        }
    }

    pub fn playback_ended(&self, token: u64) {
        if self.playing.get().is_some_and(|(_, t)| t == token) {
            self.set_playing(None);
        }
    }

    fn ask_name(self: &Rc<Self>, button: &gtk::Button, index: usize) {
        let Some(segment) = self.shown_segments.borrow().get(index).cloned() else { return };
        let popover = gtk::Popover::new();
        popover.set_parent(button);
        popover.connect_closed(|p| {
            // Só depois do clique que o fechou terminar de ser tratado
            let p = p.clone();
            gtk::glib::idle_add_local_once(move || {
                p.set_child(gtk::Widget::NONE); // desfaz o ciclo de referências com os botões
                p.unparent();
            });
        });

        let who = match segment.who().as_ref() {
            "" => "sem nome".to_string(),
            who => format!("de {who}"),
        };
        let all = format!("Todas as falas {who}");
        let one = gtk::CheckButton::builder().label("Só esta fala").active(true).build();
        let following =
            gtk::CheckButton::builder().label("Esta e as seguintes, até mudar a pessoa").group(&one).build();
        let everything = gtk::CheckButton::builder().label(&all).group(&one).build();
        // A voz já foi reconhecida: o nome costuma valer para todas as falas dela
        if segment.voice.is_some() && segment.name.is_none() {
            everything.set_active(true);
        }
        let entry = gtk::Entry::builder()
            .placeholder_text("Nome da pessoa")
            .text(segment.name.as_deref().unwrap_or(""))
            .build();
        let apply = {
            let (me, popover) = (self.clone(), popover.clone());
            let (following, everything) = (following.clone(), everything.clone());
            Rc::new(move |name: &str| {
                let scope = if following.is_active() {
                    Scope::Following
                } else if everything.is_active() {
                    Scope::All
                } else {
                    Scope::One
                };
                me.set_name(index, scope, name.trim());
                popover.popdown();
            })
        };

        let body = vbox(8);
        body.set_width_request(280);
        body.append(&entry);
        let scopes = vbox(0);
        scopes.append(&one);
        scopes.append(&following);
        scopes.append(&everything);
        body.append(&scopes);

        let mut names = self.engine.names().unwrap_or_default();
        names.retain(|n| n != ME && Some(n) != segment.name.as_ref());
        names.truncate(MAX_SUGGESTIONS);
        if segment.who() != ME {
            names.push(ME.into());
        }
        let suggestions = gtk::FlowBox::builder().selection_mode(gtk::SelectionMode::None).max_children_per_line(3).build();
        for n in names {
            let label = gtk::Label::builder().label(&n).ellipsize(gtk::pango::EllipsizeMode::End).build();
            let b = gtk::Button::builder().child(&label).tooltip_text(&n).build();
            let apply = apply.clone();
            b.connect_clicked(move |_| apply(&n));
            suggestions.append(&b);
        }
        body.append(&suggestions);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::End);
        if segment.name.is_some() {
            let remove = gtk::Button::builder().label("Remover nome").css_classes(["flat"]).build();
            let apply = apply.clone();
            remove.connect_clicked(move |_| apply(""));
            actions.append(&remove);
        }
        let save = gtk::Button::builder().label("Salvar").css_classes(["suggested-action"]).build();
        let (a, e) = (apply.clone(), entry.clone());
        save.connect_clicked(move |_| a(&e.text()));
        actions.append(&save);
        body.append(&actions);
        entry.connect_activate(move |e| apply(&e.text()));

        popover.set_child(Some(&body));
        popover.popup();
        entry.grab_focus();
    }

    fn set_name(&self, index: usize, scope: Scope, name: &str) {
        let name = (!name.is_empty()).then_some(name);
        let indexes = affected(&self.shown_segments.borrow(), index, scope);
        if let Err(e) = self.engine.set_name(self.id.get(), &indexes, name) {
            return (self.fail)(&e);
        }
        // Atualiza só os rótulos: a rolagem fica onde está
        let mut segments = self.shown_segments.borrow_mut();
        let lines = self.lines.borrow();
        for i in indexes {
            segments[i].name = name.map(Into::into);
            style_name(&lines[i].name, &segments[i]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escolhe_as_falas_afetadas() {
        let seg = |speaker: &str, name: Option<&str>| Segment {
            speaker: speaker.into(),
            name: name.map(Into::into),
            ..Default::default()
        };
        let s = [
            seg("others", None),
            seg("others", None),
            seg("me", None),
            seg("others", None),
            seg("others", Some("Ana")),
        ];
        assert_eq!(affected(&s, 0, Scope::One), [0]);
        assert_eq!(affected(&s, 0, Scope::Following), [0, 1]);
        assert_eq!(affected(&s, 0, Scope::All), [0, 1, 3]);
        assert_eq!(affected(&s, 4, Scope::All), [4]);
    }
}
