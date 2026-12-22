//! Importação de um arquivo de áudio ou vídeo, convertido com o `ffmpeg`.

use std::path::Path;
use std::process::{Command, Stdio};

/// Faixa única, com todos os participantes misturados.
pub const FILE_NAME: &str = "import.wav";

pub fn available() -> bool {
    Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// Converte para o WAV que o Whisper espera e devolve a duração em segundos.
pub fn convert(source: &Path, dir: &Path) -> Result<f64, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let out = dir.join(FILE_NAME);
    let mut input = std::ffi::OsString::from("file:");
    input.push(source);
    let mut cmd = Command::new("ffmpeg");
    // Só o protocolo de arquivo: uma playlist não pode fazer o ffmpeg acessar a rede
    cmd.args(["-nostdin", "-v", "error", "-y", "-protocol_whitelist", "file", "-i"])
        .arg(input)
        .args(["-vn", "-ac", "1", "-ar", &crate::recorder::RATE.to_string(), "-c:a", "pcm_s16le", "-f", "wav"])
        .arg(&out)
        .stdin(Stdio::null());
    crate::recorder::die_with_parent(&mut cmd);
    let result = cmd.output().map_err(|_| "Falta o ffmpeg para importar arquivos. Rode o ./setup.sh.")?;
    if !result.status.success() {
        let log = String::from_utf8_lossy(&result.stderr);
        let reason = log.lines().last().unwrap_or("motivo desconhecido");
        return Err(format!("Não consegui ler o áudio deste arquivo: {reason}"));
    }
    match crate::recorder::wav_duration(&out) {
        Some(d) if d > 0.0 => Ok(d),
        _ => Err("Este arquivo não tem áudio.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converte_para_o_formato_do_whisper() {
        if !available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("ata-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("reunião: 1.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(&source, spec).unwrap();
        (0..88_200).for_each(|i| w.write_sample((i % 200) as i16 * 50).unwrap());
        w.finalize().unwrap();
        let duration = convert(&source, &dir.join("ok")).unwrap();
        let spec = hound::WavReader::open(dir.join("ok").join(FILE_NAME)).unwrap().spec();
        std::fs::write(dir.join("texto.mp3"), "não é áudio").unwrap();
        let bad = convert(&dir.join("texto.mp3"), &dir.join("ruim"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert!((duration - 1.0).abs() < 0.05, "{duration}");
        assert_eq!((spec.channels, spec.sample_rate), (1, 16_000));
        assert!(bad.is_err());
    }
}
