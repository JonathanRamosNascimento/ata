use crate::settings::Settings;
use crate::summarize::Summary;
use crate::transcribe::Segment;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[derive(Clone)]
pub struct Meeting {
    pub id: i64,
    pub title: String,
    /// Epoch em segundos
    pub started_at: i64,
    pub duration: f64,
    /// recording | importing | queued | transcribing | summarizing | done | error
    pub status: String,
    pub error: Option<String>,
    pub has_audio: bool,
}

impl Meeting {
    pub fn idle(&self) -> bool {
        matches!(self.status.as_str(), "done" | "error")
    }
}

pub struct MeetingDetail {
    pub meeting: Meeting,
    pub summary: Option<Summary>,
    pub segments: Vec<Segment>,
}

pub struct Db(Connection);

type R<T> = Result<T, String>;
fn e(err: impl std::fmt::Display) -> String {
    format!("Banco de dados: {err}")
}

const COLS: &str = "id, title, started_at, duration, status, error, has_audio";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Meeting> {
    Ok(Meeting {
        id: r.get(0)?,
        title: r.get(1)?,
        started_at: r.get(2)?,
        duration: r.get(3)?,
        status: r.get(4)?,
        error: r.get(5)?,
        has_audio: r.get(6)?,
    })
}

impl Db {
    pub fn open(path: &Path) -> R<Self> {
        let c = Connection::open(path).map_err(e)?;
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS meetings (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 title TEXT NOT NULL DEFAULT '',
                 started_at INTEGER NOT NULL,
                 duration REAL NOT NULL DEFAULT 0,
                 status TEXT NOT NULL,
                 error TEXT,
                 has_audio INTEGER NOT NULL DEFAULT 1,
                 summary TEXT,
                 segments TEXT
             );
             CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), json TEXT NOT NULL);
             CREATE VIRTUAL TABLE IF NOT EXISTS search
                 USING fts5(body, tokenize = 'unicode61 remove_diacritics 2');",
        )
        .map_err(e)?;
        Ok(Self(c))
    }

    /// Reuniões que ficaram pela metade porque o app fechou.
    pub fn recover(&self) -> R<()> {
        self.0
            .execute(
                "UPDATE meetings SET status = 'error',
                 error = 'O app fechou antes de terminar. O áudio gravado até ali foi mantido; processe de novo.'
                 WHERE status NOT IN ('done', 'error')",
                [],
            )
            .map_err(e)?;
        Ok(())
    }

    pub fn create(&self, started_at: i64, status: &str) -> R<i64> {
        self.0
            .execute("INSERT INTO meetings (started_at, status) VALUES (?, ?)", params![started_at, status])
            .map_err(e)?;
        Ok(self.0.last_insert_rowid())
    }

    pub fn list(&self, query: &str) -> R<Vec<Meeting>> {
        let terms: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(|w| format!("\"{w}\"*"))
            .collect();
        let filter = if terms.is_empty() {
            "?1 = ''"
        } else {
            "id IN (SELECT rowid FROM search WHERE search MATCH ?1)"
        };
        let sql = format!("SELECT {COLS} FROM meetings WHERE {filter} ORDER BY started_at DESC, id DESC");
        let mut st = self.0.prepare(&sql).map_err(e)?;
        let rows = st.query_map([terms.join(" ")], row).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)
    }

    pub fn get(&self, id: i64) -> R<Option<MeetingDetail>> {
        let sql = format!("SELECT {COLS}, summary, segments FROM meetings WHERE id = ?");
        self.0
            .query_row(&sql, [id], |r| {
                let summary: Option<String> = r.get(7)?;
                let segments: Option<String> = r.get(8)?;
                Ok(MeetingDetail {
                    meeting: row(r)?,
                    summary: summary.and_then(|s| serde_json::from_str(&s).ok()),
                    segments: segments.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
                })
            })
            .optional()
            .map_err(e)
    }

    pub fn set_status(&self, id: i64, status: &str, error: Option<&str>) -> R<()> {
        self.0
            .execute("UPDATE meetings SET status = ?, error = ? WHERE id = ?", params![status, error, id])
            .map_err(e)?;
        Ok(())
    }

    pub fn set_duration(&self, id: i64, duration: f64) -> R<()> {
        self.0
            .execute("UPDATE meetings SET duration = ? WHERE id = ?", params![duration, id])
            .map_err(e)?;
        Ok(())
    }

    pub fn set_has_audio(&self, id: i64, has: bool) -> R<()> {
        self.0
            .execute("UPDATE meetings SET has_audio = ? WHERE id = ?", params![has, id])
            .map_err(e)?;
        Ok(())
    }

    pub fn set_title(&self, id: i64, title: &str) -> R<()> {
        self.0
            .execute("UPDATE meetings SET title = ? WHERE id = ?", params![title, id])
            .map_err(e)?;
        self.reindex(id)
    }

    pub fn set_segments(&self, id: i64, segments: &[Segment]) -> R<()> {
        let json = serde_json::to_string(segments).map_err(e)?;
        self.0
            .execute("UPDATE meetings SET segments = ? WHERE id = ?", params![json, id])
            .map_err(e)?;
        self.reindex(id)
    }

    /// Nomes já usados nas falas, começando pelas reuniões mais recentes.
    pub fn names(&self) -> R<Vec<String>> {
        let sql = "SELECT json_extract(j.value, '$.name') AS name
                   FROM (SELECT id, segments FROM meetings WHERE segments IS NOT NULL ORDER BY id DESC LIMIT 30) m,
                        json_each(m.segments) j
                   WHERE name IS NOT NULL GROUP BY name ORDER BY MAX(m.id) DESC, COUNT(*) DESC";
        let mut st = self.0.prepare(sql).map_err(e)?;
        let rows = st.query_map([], |r| r.get(0)).map_err(e)?;
        rows.collect::<Result<_, _>>().map_err(e)
    }

    /// Grava a ata. Um título que a pessoa escreveu não é substituído.
    pub fn set_summary(&self, id: i64, summary: &Summary) -> R<()> {
        let json = serde_json::to_string(summary).map_err(e)?;
        self.0
            .execute(
                "UPDATE meetings SET summary = ?1, title = CASE title WHEN '' THEN ?2 ELSE title END WHERE id = ?3",
                params![json, summary.titulo, id],
            )
            .map_err(e)?;
        self.reindex(id)
    }

    pub fn delete(&self, id: i64) -> R<()> {
        self.0.execute("DELETE FROM meetings WHERE id = ?", [id]).map_err(e)?;
        self.0.execute("DELETE FROM search WHERE rowid = ?", [id]).map_err(e)?;
        Ok(())
    }

    fn reindex(&self, id: i64) -> R<()> {
        let Some(m) = self.get(id)? else { return Ok(()) };
        let mut body = crate::export::markdown(&m);
        body.push_str(&m.segments.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join("\n"));
        self.0.execute("DELETE FROM search WHERE rowid = ?", [id]).map_err(e)?;
        self.0
            .execute("INSERT INTO search (rowid, body) VALUES (?, ?)", params![id, body])
            .map_err(e)?;
        Ok(())
    }

    pub fn settings(&self) -> R<Settings> {
        let json: Option<String> = self
            .0
            .query_row("SELECT json FROM settings WHERE id = 1", [], |r| r.get(0))
            .optional()
            .map_err(e)?;
        Ok(json.and_then(|j| serde_json::from_str(&j).ok()).unwrap_or_default())
    }

    pub fn save_settings(&self, s: &Settings) -> R<()> {
        let json = serde_json::to_string(s).map_err(e)?;
        self.0
            .execute("INSERT OR REPLACE INTO settings (id, json) VALUES (1, ?)", [json])
            .map_err(e)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busca_ignora_acento_e_respeita_titulo_editado() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let id = db.create(1, "recording").unwrap();
        let other = db.create(2, "recording").unwrap();
        db.set_segments(id, &[Segment {
            start_ms: 0, end_ms: 1, speaker: "me".into(), text: "Falamos da integração com a Jadlog".into(),
            name: Some("Adriel".into()), ..Default::default()
        }]).unwrap();
        let hits = |q: &str| db.list(q).unwrap().iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(hits("integracao jad"), [id]);
        assert_eq!(hits("adriel"), [id]);
        assert_eq!(db.names().unwrap(), ["Adriel"]);
        assert_eq!(hits(""), [other, id]);
        assert!(hits("\"OR* )").is_empty());

        db.set_title(id, "Meu título").unwrap();
        db.set_summary(id, &Summary { titulo: "Do modelo".into(), ..Default::default() }).unwrap();
        db.set_summary(other, &Summary { titulo: "Do modelo".into(), ..Default::default() }).unwrap();
        assert_eq!(db.get(id).unwrap().unwrap().meeting.title, "Meu título");
        assert_eq!(db.get(other).unwrap().unwrap().meeting.title, "Do modelo");
        db.delete(id).unwrap();
        assert!(hits("jadlog").is_empty());
    }
}
