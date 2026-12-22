//! Toca um trecho de áudio pelo `pacat`, pulando os silêncios longos.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Folga nas pontas: os tempos do Whisper costumam cortar o começo da palavra.
const MARGIN_MS: i64 = 250;
const FRAME: usize = crate::recorder::RATE as usize / 10;
/// Quadros de silêncio (100 ms) mantidos em sequência; o resto é pulado.
const KEEP_SILENT: usize = 6;

#[derive(Default)]
struct Current {
    /// Muda a cada play ou stop: quem ficou com um número velho desiste
    token: u64,
    child: Option<Child>,
}

#[derive(Default)]
pub struct Player(Mutex<Current>);

impl Player {
    pub fn stop(&self) -> u64 {
        let mut cur = self.0.lock().unwrap();
        cur.token += 1;
        if let Some(mut c) = cur.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
        cur.token
    }

    /// Começa a tocar e devolve o número desta reprodução. `done` só é chamado
    /// se ela chegar ao fim ou falhar, não quando é interrompida.
    pub fn play(
        self: &Arc<Self>,
        file: PathBuf,
        start_ms: i64,
        end_ms: i64,
        done: impl FnOnce(u64, Option<String>) + Send + 'static,
    ) -> u64 {
        let token = self.stop();
        let me = self.clone();
        std::thread::spawn(move || {
            let result = read(&file, start_ms, end_ms).and_then(|samples| me.run(token, &skip_silence(&samples)));
            match result {
                Ok(true) => done(token, None),
                Ok(false) => {}
                Err(e) => done(token, Some(e)),
            }
        });
        token
    }

    /// Devolve `false` se foi interrompido.
    fn run(&self, token: u64, samples: &[i16]) -> Result<bool, String> {
        let mut cmd = Command::new("pacat");
        cmd.args(["--playback", "--raw", "--format=s16le", "--rate=16000", "--channels=1", "--latency-msec=100"])
            .args(["--client-name=Ata", "--stream-name=Trecho da reunião"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::recorder::die_with_parent(&mut cmd);
        let mut stdin = {
            let mut cur = self.0.lock().unwrap();
            if cur.token != token {
                return Ok(false);
            }
            let mut child = cmd.spawn().map_err(|e| format!("Não consegui iniciar o pacat: {e}"))?;
            let stdin = child.stdin.take().unwrap();
            cur.child = Some(child);
            stdin
        };
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        // Falha aqui é o pacat ter sido encerrado; o motivo sai logo abaixo
        let _ = stdin.write_all(&bytes);
        drop(stdin);
        loop {
            {
                let mut cur = self.0.lock().unwrap();
                if cur.token != token {
                    return Ok(false);
                }
                let status = cur.child.as_mut().unwrap().try_wait().map_err(|e| e.to_string())?;
                if let Some(status) = status {
                    cur.child = None;
                    return if status.success() { Ok(true) } else { Err("Não consegui tocar o áudio.".into()) };
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn read(file: &PathBuf, start_ms: i64, end_ms: i64) -> Result<Vec<i16>, String> {
    let err = |e: &dyn std::fmt::Display| format!("Não consegui abrir o áudio: {e}");
    let mut wav = hound::WavReader::open(file).map_err(|e| err(&e))?;
    let at = |ms: i64| (ms.max(0) as u64 * crate::recorder::RATE as u64 / 1000).min(wav.duration() as u64) as u32;
    let (from, to) = (at(start_ms - MARGIN_MS), at(end_ms + MARGIN_MS));
    wav.seek(from).map_err(|e| err(&e))?;
    wav.samples::<i16>().take(to.saturating_sub(from) as usize).collect::<Result<_, _>>().map_err(|e| err(&e))
}

/// Um trecho pode ter minutos de silêncio no meio: deixa só uma pausa curta.
fn skip_silence(samples: &[i16]) -> Vec<i16> {
    let peak = |s: &[i16]| s.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    let floor = (peak(samples) / 33).max(100);
    let mut out = Vec::with_capacity(samples.len());
    let mut silent = 0;
    for frame in samples.chunks(FRAME) {
        silent = if peak(frame) <= floor { silent + 1 } else { 0 };
        if silent <= KEEP_SILENT {
            out.extend_from_slice(frame);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encurta_so_o_silencio_longo() {
        let speech = vec![5000i16; FRAME * 10];
        let long = [speech.clone(), vec![20; FRAME * 100], speech.clone()].concat();
        assert_eq!(skip_silence(&long).len(), FRAME * (20 + KEEP_SILENT));
        let short = [speech.clone(), vec![20; FRAME * 3], speech].concat();
        assert_eq!(skip_silence(&short), short);
    }
}
