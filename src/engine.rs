//! Núcleo do app: gravação em curso, fila de processamento e consultas.
//! Não conhece a interface; avisa mudanças pelo canal de eventos.

use crate::db::{Db, Meeting, MeetingDetail};
use crate::player::Player;
use crate::recorder::{self, Recording, Source};
use crate::settings::Settings;
use crate::transcribe::Segment;
use crate::{data_dir, export, import, summarize, transcribe, voices};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

type R<T> = Result<T, String>;

pub enum Event {
    /// Algo mudou no banco ou na gravação
    Changed,
    Progress { id: i64, percent: u32 },
    /// O trecho tocou até o fim, ou falhou
    PlaybackEnded { token: u64, error: Option<String> },
    ShowWindow,
    Quit,
}

#[derive(Clone, Copy)]
struct Job {
    id: i64,
    transcribe: bool,
}

pub struct RecordingStatus {
    pub meeting_id: i64,
    pub elapsed: f64,
    pub mic: f32,
    pub system: f32,
    pub mic_muted: bool,
    pub error: Option<String>,
}

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub struct Diagnostics {
    pub checks: Vec<Check>,
    pub models: Vec<String>,
}

pub struct Engine {
    db: Mutex<Db>,
    recording: Mutex<Option<Recording>>,
    player: Arc<Player>,
    jobs: mpsc::Sender<Job>,
    events: async_channel::Sender<Event>,
}

fn meeting_dir(id: i64) -> PathBuf {
    data_dir().join("meetings").join(id.to_string())
}

fn epoch(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn notify(title: &str, body: &str) {
    if let Ok(mut c) = Command::new("notify-send").args(["-a", "Ata", "--", title, body]).spawn() {
        std::thread::spawn(move || c.wait());
    }
}

fn ensure_idle(m: &Meeting) -> R<()> {
    if m.idle() {
        Ok(())
    } else {
        Err("Espere esta reunião terminar de ser processada.".into())
    }
}

impl Engine {
    /// Abre o banco e inicia a fila. Só a instância principal pode chamar:
    /// reuniões em andamento no banco são marcadas como interrompidas.
    pub fn open(events: async_channel::Sender<Event>) -> R<Arc<Self>> {
        use std::os::unix::fs::PermissionsExt;
        let dir = data_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // Só o seu usuário lê as gravações
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
        let db = Db::open(&dir.join("ata.db"))?;
        db.recover()?;

        let (jobs, rx) = mpsc::channel();
        let engine = Arc::new(Self { db: Mutex::new(db), recording: Mutex::new(None), player: Arc::default(), jobs, events });
        let worker = engine.clone();
        std::thread::spawn(move || worker.work(rx));
        Ok(engine)
    }

    fn db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().unwrap()
    }

    pub fn send(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    pub fn start(&self) -> R<i64> {
        let mut rec = self.recording.lock().unwrap();
        if let Some(r) = rec.as_ref() {
            return Ok(r.meeting_id);
        }
        // Senão o trecho tocando entraria na gravação
        self.player.stop();
        let id = self.db().create(epoch(SystemTime::now()), "recording")?;
        match Recording::start(id, &meeting_dir(id)) {
            Ok(r) => *rec = Some(r),
            Err(e) => {
                self.db().delete(id)?;
                let _ = std::fs::remove_dir_all(meeting_dir(id));
                return Err(e);
            }
        }
        drop(rec);
        self.send(Event::Changed);
        Ok(id)
    }

    pub fn stop(&self) -> R<Option<i64>> {
        let Some(rec) = self.recording.lock().unwrap().take() else { return Ok(None) };
        let id = rec.meeting_id;
        let duration = rec.stop();
        self.db().set_duration(id, duration)?;
        self.enqueue(Job { id, transcribe: true })?;
        Ok(Some(id))
    }

    /// Converte o arquivo e o põe na fila. Demora: não chamar na thread da interface.
    pub fn import(&self, file: &Path) -> R<i64> {
        // A data do arquivo é o melhor palpite de quando a reunião aconteceu
        let modified = std::fs::metadata(file).and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", file.display()))?;
        let id = self.db().create(epoch(modified), "importing")?;
        self.send(Event::Changed);
        match import::convert(file, &meeting_dir(id)) {
            Ok(duration) => {
                self.db().set_duration(id, duration)?;
                self.enqueue(Job { id, transcribe: true })?;
                Ok(id)
            }
            Err(e) => {
                self.db().delete(id)?;
                let _ = std::fs::remove_dir_all(meeting_dir(id));
                self.send(Event::Changed);
                Err(e)
            }
        }
    }

    /// Grava ou para, avisando por notificação: usado pela bandeja e pelo `--toggle`.
    pub fn toggle(&self) {
        let recording = self.recording.lock().unwrap().is_some();
        let result = if recording { self.stop().map(|_| ()) } else { self.start().map(|_| ()) };
        match result {
            Ok(()) => notify(if recording { "Gravação encerrada" } else { "Gravando a reunião" }, ""),
            Err(e) => notify("Não consegui gravar", &e),
        }
    }

    fn enqueue(&self, job: Job) -> R<()> {
        self.db().set_status(job.id, "queued", None)?;
        self.jobs.send(job).map_err(|e| e.to_string())?;
        self.send(Event::Changed);
        Ok(())
    }

    /// Um trabalho por vez: transcrição e resumo disputam a mesma placa de vídeo.
    fn work(&self, jobs: mpsc::Receiver<Job>) {
        for job in jobs {
            let result = self.process(job);
            let db = self.db();
            let title = db.get(job.id).ok().flatten().map(|m| m.meeting.title);
            // A reunião pode ter sido excluída enquanto esperava na fila.
            if let Some(title) = title {
                let _ = match &result {
                    Ok(()) => db.set_status(job.id, "done", None),
                    Err(e) => db.set_status(job.id, "error", Some(e)),
                };
                match &result {
                    Ok(()) => notify("Ata pronta", &title),
                    Err(e) => notify("Não consegui processar a reunião", e),
                }
            }
            drop(db);
            self.send(Event::Changed);
        }
    }

    fn process(&self, job: Job) -> R<()> {
        let settings = self.db().settings()?;
        let Some(detail) = self.db().get(job.id)? else { return Ok(()) };
        let stage = |name: &str| -> R<()> {
            self.db().set_status(job.id, name, None)?;
            self.send(Event::Progress { id: job.id, percent: 0 });
            self.send(Event::Changed);
            Ok(())
        };
        let progress = |percent: u32| self.send(Event::Progress { id: job.id, percent });

        let mut segments = detail.segments;
        if job.transcribe {
            if detail.meeting.duration == 0.0 {
                // O app caiu durante a gravação: a duração vem do próprio áudio.
                if let Some(d) = recorder::wav_duration(&meeting_dir(job.id).join(Source::System.file_name())) {
                    self.db().set_duration(job.id, d)?;
                }
            }
            let old = segments;
            let dir = meeting_dir(job.id);
            let turns = match voices::models() {
                Some(models) => {
                    stage("separating")?;
                    transcribe::find_voices(&dir, &models, progress)
                }
                None => vec![],
            };
            stage("transcribing")?;
            segments = transcribe::run(&dir, &settings, &turns, progress)?;
            transcribe::keep_names(&mut segments, &old);
            self.db().set_segments(job.id, &segments)?;
        }
        if segments.is_empty() && meeting_dir(job.id).join(import::FILE_NAME).is_file() {
            return Err("Nenhuma fala encontrada no arquivo importado.".into());
        }
        if segments.is_empty() {
            return Err("Nenhuma fala encontrada no áudio. Confira se a saída de som e o microfone padrão são os que você usou na reunião.".into());
        }
        if job.transcribe && settings.delete_audio {
            let _ = std::fs::remove_dir_all(meeting_dir(job.id));
            self.db().set_has_audio(job.id, false)?;
        }
        stage("summarizing")?;
        let summary = summarize::run(&segments, &settings, progress)?;
        self.db().set_summary(job.id, &summary)
    }

    pub fn recording_status(&self) -> Option<RecordingStatus> {
        let rec = self.recording.lock().unwrap();
        rec.as_ref().map(|r| {
            let (mic, system) = r.levels();
            RecordingStatus {
                meeting_id: r.meeting_id,
                elapsed: r.elapsed(),
                mic,
                system,
                mic_muted: r.mic_muted(),
                error: r.error(),
            }
        })
    }

    pub fn toggle_mic(&self) {
        if let Some(r) = self.recording.lock().unwrap().as_ref() {
            r.set_mic_muted(!r.mic_muted());
        }
    }

    pub fn list(&self, query: &str) -> R<Vec<Meeting>> {
        self.db().list(query)
    }

    pub fn get(&self, id: i64) -> R<Option<MeetingDetail>> {
        self.db().get(id)
    }

    pub fn rename(&self, id: i64, title: &str) -> R<()> {
        self.db().set_title(id, title)?;
        self.send(Event::Changed);
        Ok(())
    }

    pub fn set_task_done(&self, id: i64, index: usize, done: bool) -> R<()> {
        let db = self.db();
        if let Some(mut s) = db.get(id)?.and_then(|m| m.summary) {
            if let Some(t) = s.tarefas.get_mut(index) {
                t.feita = done;
                db.set_summary(id, &s)?;
            }
        }
        Ok(())
    }

    /// Diz quem falou nos trechos indicados; `None` apaga o nome.
    pub fn set_name(&self, id: i64, indexes: &[usize], name: Option<&str>) -> R<()> {
        let db = self.db();
        let mut m = db.get(id)?.ok_or("Reunião não encontrada.")?;
        // Durante o resumo pode: só a transcrição regrava as falas
        if m.meeting.status != "summarizing" {
            ensure_idle(&m.meeting)?;
        }
        for &i in indexes {
            if let Some(s) = m.segments.get_mut(i) {
                s.name = name.map(Into::into);
            }
        }
        db.set_segments(id, &m.segments)
    }

    pub fn names(&self) -> R<Vec<String>> {
        self.db().names()
    }

    fn audio_of(id: i64, segment: &Segment) -> PathBuf {
        meeting_dir(id).join(match segment.speaker.as_str() {
            "me" => Source::Mic.file_name(),
            "others" => Source::System.file_name(),
            _ => import::FILE_NAME,
        })
    }

    pub fn can_play(&self, id: i64, segment: &Segment) -> bool {
        Self::audio_of(id, segment).is_file()
    }

    pub fn play(&self, id: i64, segment: &Segment) -> u64 {
        let events = self.events.clone();
        self.player.play(Self::audio_of(id, segment), segment.start_ms, segment.end_ms, move |token, error| {
            let _ = events.try_send(Event::PlaybackEnded { token, error });
        })
    }

    pub fn stop_playback(&self) {
        self.player.stop();
    }

    pub fn delete(&self, id: i64) -> R<()> {
        {
            let db = self.db();
            let Some(m) = db.get(id)? else { return Ok(()) };
            ensure_idle(&m.meeting)?;
            db.delete(id)?;
        }
        let _ = std::fs::remove_dir_all(meeting_dir(id));
        self.send(Event::Changed);
        Ok(())
    }

    pub fn reprocess(&self, id: i64, transcribe: bool) -> R<()> {
        let m = self.get(id)?.ok_or("Reunião não encontrada.")?;
        ensure_idle(&m.meeting)?;
        let has = |name: &str| meeting_dir(id).join(name).is_file();
        if transcribe && !has(Source::System.file_name()) && !has(import::FILE_NAME) {
            return Err("O áudio desta reunião não está mais disponível.".into());
        }
        self.enqueue(Job { id, transcribe })
    }

    pub fn export(&self, id: i64, docs: &Path) -> R<PathBuf> {
        export::save(&self.get(id)?.ok_or("Reunião não encontrada.")?, docs)
    }

    pub fn settings(&self) -> R<Settings> {
        self.db().settings()
    }

    pub fn save_settings(&self, settings: &Settings) -> R<()> {
        self.db().save_settings(settings)
    }

    /// Há gravação ou processamento em andamento?
    pub fn busy(&self) -> bool {
        self.recording.lock().unwrap().is_some()
            || self.list("").unwrap_or_default().iter().any(|m| !m.idle())
    }

    pub fn diagnostics(&self) -> R<Diagnostics> {
        let s = self.settings()?;
        let mic = recorder::default_device(Source::Mic);
        let sys = recorder::default_device(Source::System);
        let parec = Command::new("parec").arg("--version").output().is_ok();
        let ffmpeg = import::available();
        let bin = transcribe::whisper_bin();
        let models = summarize::local_models(&s);
        let has_model = std::path::Path::new(&s.whisper_model).is_file();
        let ollama_ok = models.as_ref().is_ok_and(|m| summarize::model_installed(m, &s.ollama_model));
        let missing = |what: &str| format!("{what}. Rode o ./setup.sh");
        let checks = vec![
            Check {
                name: "Microfone",
                ok: parec && mic.is_some(),
                detail: if parec { mic.unwrap_or("Nenhum microfone padrão".into()) } else { missing("Falta o parec (libpulse)") },
            },
            Check {
                name: "Som do sistema",
                ok: parec && sys.is_some(),
                detail: if parec { sys.unwrap_or("Nenhuma saída padrão".into()) } else { missing("Falta o parec (libpulse)") },
            },
            Check {
                name: "Transcrição",
                ok: bin.is_some() && has_model,
                detail: match &bin {
                    None => missing("Falta o whisper-cli"),
                    Some(_) if !has_model => missing("Falta o modelo do Whisper"),
                    Some(b) => b.to_string_lossy().into(),
                },
            },
            Check {
                name: "Filtro de silêncio",
                ok: transcribe::vad_model().is_some(),
                detail: if transcribe::vad_model().is_some() { "Silero VAD".into() } else { missing("Opcional, reduz frases inventadas") },
            },
            Check {
                name: "Separação de vozes",
                ok: voices::models().is_some(),
                detail: if voices::models().is_some() { "pyannote e CAM++".into() } else { missing("Opcional, separa quem fala") },
            },
            Check {
                name: "Importar arquivos",
                ok: ffmpeg,
                detail: if ffmpeg { "ffmpeg".into() } else { missing("Falta o ffmpeg") },
            },
            Check {
                name: "Resumo",
                ok: ollama_ok,
                detail: match &models {
                    Err(e) => e.clone(),
                    Ok(_) if ollama_ok => s.ollama_model.clone(),
                    Ok(_) => format!("Rode: ollama pull {}", s.ollama_model),
                },
            },
        ];
        Ok(Diagnostics { checks, models: models.unwrap_or_default() })
    }
}
