//! Ata em Markdown.

use crate::db::MeetingDetail;
use crate::summarize;
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// Data e hora local no formato pedido, sem trazer uma biblioteca de fuso.
fn local_time(epoch: i64, format: &std::ffi::CStr) -> String {
    let mut buf = [0u8; 64];
    let n = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&epoch, &mut tm);
        libc::strftime(buf.as_mut_ptr().cast(), buf.len(), format.as_ptr(), &tm)
    };
    String::from_utf8_lossy(&buf[..n]).into()
}

pub fn markdown(m: &MeetingDetail) -> String {
    let mut o = String::new();
    let title = if m.meeting.title.is_empty() { "Reunião" } else { &m.meeting.title };
    let when = local_time(m.meeting.started_at, c"%d/%m/%Y às %H:%M");
    let minutes = (m.meeting.duration / 60.0).ceil() as i64;
    let _ = writeln!(o, "# {title}\n\n{when}, {minutes} min\n");
    if let Some(s) = &m.summary {
        let _ = writeln!(o, "## Resumo\n\n{}\n", s.resumo);
        if !s.decisoes.is_empty() {
            let _ = writeln!(o, "## Decisões\n");
            s.decisoes.iter().for_each(|d| { let _ = writeln!(o, "- {d}"); });
            o.push('\n');
        }
        if !s.tarefas.is_empty() {
            let _ = writeln!(o, "## Tarefas\n");
            for t in &s.tarefas {
                let extra: Vec<&str> = [&t.responsavel, &t.prazo]
                    .into_iter()
                    .filter_map(|x| x.as_deref().filter(|v| !v.is_empty()))
                    .collect();
                let extra = if extra.is_empty() { String::new() } else { format!(" ({})", extra.join(", ")) };
                let _ = writeln!(o, "- [{}] {}{extra}", if t.feita { "x" } else { " " }, t.descricao);
            }
            o.push('\n');
        }
        if !s.topicos.is_empty() {
            let _ = writeln!(o, "## Assuntos\n");
            for t in &s.topicos {
                let _ = writeln!(o, "### {}\n", t.titulo);
                t.pontos.iter().for_each(|p| { let _ = writeln!(o, "- {p}"); });
                o.push('\n');
            }
        }
        if !s.duvidas.is_empty() {
            let _ = writeln!(o, "## Em aberto\n");
            s.duvidas.iter().for_each(|d| { let _ = writeln!(o, "- {d}"); });
            o.push('\n');
        }
    }
    if !m.segments.is_empty() {
        let _ = writeln!(o, "## Transcrição\n\n{}", summarize::transcript_lines(&m.segments).join("\n\n"));
    }
    o
}

/// Salva a ata em `docs/Atas` e devolve o caminho.
pub fn save(m: &MeetingDetail, docs: &Path) -> Result<PathBuf, String> {
    let dir = docs.join("Atas");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let slug: String = m
        .meeting
        .title
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { ' ' })
        .take(80)
        .collect();
    let slug = slug.split_whitespace().collect::<Vec<_>>().join(" ");
    let slug = if slug.is_empty() { "Reunião".to_string() } else { slug };
    let path = dir.join(format!("{} {slug}.md", local_time(m.meeting.started_at, c"%Y-%m-%d %Hh%M")));
    std::fs::write(&path, markdown(m)).map_err(|e| e.to_string())?;
    Ok(path)
}
