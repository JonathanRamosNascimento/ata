//! Captura de áudio pelo PipeWire/PulseAudio.
//!
//! Duas faixas independentes (microfone e som do sistema), cada uma lida de um
//! processo `parec`. Se a saída ou entrada padrão mudar no meio da reunião
//! (plugar um fone, por exemplo), o `parec` é reaberto no dispositivo novo.
//! Buracos na captura viram silêncio, para as duas faixas ficarem alinhadas.

use std::fs::File;
use std::io::{BufWriter, Read};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const RATE: u32 = 16_000;
/// Atraso tolerado em relação ao relógio antes de completar com silêncio (0,5 s).
const MAX_LAG: u64 = RATE as u64 / 2;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    Mic,
    System,
}

impl Source {
    pub fn file_name(self) -> &'static str {
        match self {
            Source::Mic => "mic.wav",
            Source::System => "system.wav",
        }
    }
}

fn pactl(arg: &str) -> Option<String> {
    let out = Command::new("pactl").arg(arg).output().ok()?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !name.is_empty()).then_some(name)
}

pub fn default_device(source: Source) -> Option<String> {
    match source {
        Source::Mic => pactl("get-default-source"),
        Source::System => pactl("get-default-sink").map(|s| format!("{s}.monitor")),
    }
}

struct Track {
    source: Source,
    level: AtomicU32,
    child: Mutex<Option<Child>>,
    done: AtomicBool,
    error: Mutex<Option<String>>,
}

pub struct Recording {
    pub meeting_id: i64,
    started: Instant,
    stop: Arc<AtomicBool>,
    mic_muted: Arc<AtomicBool>,
    tracks: Vec<Arc<Track>>,
    threads: Vec<JoinHandle<()>>,
}

impl Recording {
    pub fn start(meeting_id: i64, dir: &Path) -> Result<Self, String> {
        for source in [Source::Mic, Source::System] {
            default_device(source).ok_or(match source {
                Source::Mic => "Nenhum microfone padrão encontrado.",
                Source::System => "Nenhuma saída de áudio padrão encontrada.",
            })?;
        }
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;

        let started = Instant::now();
        let stop = Arc::new(AtomicBool::new(false));
        let mic_muted = Arc::new(AtomicBool::new(false));
        let mut tracks = vec![];
        let mut threads = vec![];
        for source in [Source::Mic, Source::System] {
            let writer = create_wav(&dir.join(source.file_name()))?;
            let track = Arc::new(Track {
                source,
                level: AtomicU32::new(0),
                child: Mutex::new(None),
                done: AtomicBool::new(false),
                error: Mutex::new(None),
            });
            let (t, s, m) = (track.clone(), stop.clone(), mic_muted.clone());
            threads.push(thread::spawn(move || {
                if let Err(e) = capture(&t, writer, started, &s, &m) {
                    *t.error.lock().unwrap() = Some(e);
                }
                t.done.store(true, Ordering::SeqCst);
            }));
            let (t, s) = (track.clone(), stop.clone());
            threads.push(thread::spawn(move || supervise(&t, &s)));
            tracks.push(track);
        }
        Ok(Self { meeting_id, started, stop, mic_muted, tracks, threads })
    }

    pub fn elapsed(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    /// Pico recente (0 a 1) de cada faixa: (microfone, sistema).
    pub fn levels(&self) -> (f32, f32) {
        let l = |i: usize| f32::from_bits(self.tracks[i].level.load(Ordering::Relaxed));
        (l(0), l(1))
    }

    pub fn error(&self) -> Option<String> {
        self.tracks.iter().find_map(|t| t.error.lock().unwrap().clone())
    }

    pub fn mic_muted(&self) -> bool {
        self.mic_muted.load(Ordering::Relaxed)
    }

    pub fn set_mic_muted(&self, muted: bool) {
        self.mic_muted.store(muted, Ordering::Relaxed);
    }

    /// Encerra a captura e devolve a duração em segundos.
    pub fn stop(self) -> f64 {
        let duration = self.elapsed();
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads {
            let _ = t.join();
        }
        duration
    }
}

type Wav = hound::WavWriter<BufWriter<File>>;

fn create_wav(path: &PathBuf) -> Result<Wav, String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    hound::WavWriter::create(path, spec).map_err(|e| format!("Não consegui criar o áudio: {e}"))
}

pub fn wav_duration(path: &Path) -> Option<f64> {
    let r = hound::WavReader::open(path).ok()?;
    Some(r.duration() as f64 / r.spec().sample_rate as f64)
}

/// Se o app morrer, o processo filho morre junto em vez de seguir sozinho.
pub fn die_with_parent(cmd: &mut Command) {
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
}

fn spawn_parec(device: &str) -> Result<Child, String> {
    let mut cmd = Command::new("parec");
    cmd.arg(format!("--device={device}"))
        .args(["--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=50"])
        .args(["--client-name=Ata", "--stream-name=Gravação de reunião"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    die_with_parent(&mut cmd);
    cmd.spawn().map_err(|e| format!("Não consegui iniciar o parec: {e}"))
}

fn capture(
    track: &Track,
    mut wav: Wav,
    started: Instant,
    stop: &AtomicBool,
    mic_muted: &AtomicBool,
) -> Result<(), String> {
    let now = || (started.elapsed().as_secs_f64() * RATE as f64) as u64;
    let write_err = |e: hound::Error| format!("Falha ao gravar o áudio em disco: {e}");
    let mut written: u64 = 0;
    let mut last_flush = Instant::now();
    let mut buf = [0u8; 3200]; // 100 ms

    while !stop.load(Ordering::SeqCst) {
        let Some(device) = default_device(track.source) else {
            thread::sleep(Duration::from_millis(500));
            continue;
        };
        let mut child = spawn_parec(&device)?;
        let mut out = child.stdout.take().unwrap();
        *track.child.lock().unwrap() = Some(child);

        // Um read pode devolver número ímpar de bytes; guarda a sobra.
        let mut have = 0;
        loop {
            let n = match out.read(&mut buf[have..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            have += n;
            let whole = have & !1;
            let samples = (whole / 2) as u64;
            let expected = now();
            if written + samples + MAX_LAG < expected {
                let gap = expected - written - samples;
                pad(&mut wav, gap).map_err(write_err)?;
                written += gap;
            }
            let muted = track.source == Source::Mic && mic_muted.load(Ordering::Relaxed);
            let mut peak = 0u16;
            for b in buf[..whole].as_chunks::<2>().0 {
                let s = if muted { 0 } else { i16::from_le_bytes(*b) };
                peak = peak.max(s.unsigned_abs());
                wav.write_sample(s).map_err(write_err)?;
            }
            written += samples;
            buf.copy_within(whole..have, 0);
            have -= whole;

            let old = f32::from_bits(track.level.load(Ordering::Relaxed));
            let new = (peak as f32 / 32768.0).max(old * 0.8);
            track.level.store(new.to_bits(), Ordering::Relaxed);

            // Atualiza o cabeçalho do WAV: se o app cair, o áudio até aqui é válido.
            if last_flush.elapsed() > Duration::from_secs(5) {
                wav.flush().map_err(write_err)?;
                last_flush = Instant::now();
            }
        }
        track.level.store(0, Ordering::Relaxed);
        if let Some(mut c) = track.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if !stop.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(200));
        }
    }
    let end = now();
    if written < end {
        pad(&mut wav, end - written).map_err(write_err)?;
    }
    wav.finalize().map_err(write_err)
}

fn pad(wav: &mut Wav, n: u64) -> Result<(), hound::Error> {
    for _ in 0..n {
        wav.write_sample(0i16)?;
    }
    Ok(())
}

/// Mata o `parec` quando a gravação termina ou o dispositivo padrão muda.
fn supervise(track: &Track, stop: &AtomicBool) {
    let kill = || {
        if let Some(c) = track.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    };
    let mut current = default_device(track.source);
    let mut last_check = Instant::now();
    while !track.done.load(Ordering::SeqCst) {
        if stop.load(Ordering::SeqCst) {
            kill();
        } else if last_check.elapsed() > Duration::from_millis(1500) {
            last_check = Instant::now();
            let device = default_device(track.source);
            if device.is_some() && device != current {
                current = device;
                kill();
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}
