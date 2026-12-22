//! Transcrição com o `whisper-cli` do whisper.cpp, uma faixa por vez.

use crate::recorder::Source;
use crate::settings::Settings;
use crate::voices::{self, Turn};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Segment {
    pub start_ms: i64,
    pub end_ms: i64,
    /// "me" (microfone), "others" (som do sistema) ou "" (arquivo importado, sem distinção)
    pub speaker: String,
    pub text: String,
    /// Quem falou, quando a pessoa disse
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Voz reconhecida pelo som, a partir de 0
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<u32>,
}

impl Segment {
    /// Identificada como a mesma pessoa, mesmo que em faixas diferentes
    pub fn same_person(&self, other: &Segment) -> bool {
        self.who() == other.who()
    }

    /// Como a fala é identificada na tela. Vazio se não se sabe.
    pub fn who(&self) -> Cow<'_, str> {
        match (&self.name, self.voice, self.speaker.as_str()) {
            (Some(n), ..) => n.as_str().into(),
            (None, Some(v), _) => format!("Voz {}", v + 1).into(),
            (None, None, "me") => ME.into(),
            (None, None, "others") => "Outros".into(),
            _ => "".into(),
        }
    }
}

/// Nome que representa quem usa o app
pub const ME: &str = "Você";

/// Ao transcrever de novo, os trechos mudam: cada um herda o nome do trecho
/// antigo com que mais coincide no tempo.
///
/// Se só agora as vozes foram separadas, os trechos antigos podiam misturar
/// pessoas. Aí cada nome vai apenas para a voz em que mais aparece.
pub fn keep_names(new: &mut [Segment], old: &[Segment]) {
    let overlap = |o: &Segment, n: &Segment| o.end_ms.min(n.end_ms) - o.start_ms.max(n.start_ms);
    if new.iter().any(|s| s.voice.is_some()) && old.iter().all(|s| s.voice.is_none()) {
        let mut shared: HashMap<(u32, &str), i64> = HashMap::new();
        for n in new.iter() {
            for o in old.iter().filter(|o| o.speaker == n.speaker) {
                if let (Some(v), Some(name)) = (n.voice, &o.name) {
                    *shared.entry((v, name)).or_default() += overlap(o, n).max(0);
                }
            }
        }
        let best = |same: &dyn Fn(&(u32, &str)) -> bool| {
            shared.iter().filter(|(k, _)| same(k)).max_by_key(|(k, ms)| (**ms, **k)).map(|(k, _)| *k)
        };
        let names: HashMap<u32, String> = shared
            .iter()
            .filter(|(k, ms)| **ms > 0 && best(&|o| o.0 == k.0) == Some(**k) && best(&|o| o.1 == k.1) == Some(**k))
            .map(|(k, _)| (k.0, k.1.to_string()))
            .collect();
        for n in new.iter_mut().filter(|n| n.voice.is_some()) {
            n.name = n.voice.and_then(|v| names.get(&v).cloned());
        }
    }
    let separated = old.iter().any(|s| s.voice.is_some());
    for n in new.iter_mut().filter(|n| separated || n.voice.is_none()) {
        n.name = old
            .iter()
            .filter(|o| o.speaker == n.speaker && overlap(o, n) > 0)
            .max_by_key(|o| overlap(o, n))
            .and_then(|o| o.name.clone());
    }
}

#[derive(Deserialize)]
struct WhisperOut {
    transcription: Vec<WhisperSeg>,
}
#[derive(Deserialize)]
struct WhisperSeg {
    offsets: Offsets,
    text: String,
}
#[derive(Deserialize)]
struct Offsets {
    from: i64,
    to: i64,
}

pub fn whisper_bin() -> Option<PathBuf> {
    let local = crate::data_dir().join("bin/whisper-cli");
    if local.is_file() {
        return Some(local);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|p| p.join("whisper-cli"))
        .find(|p| p.is_file())
}

pub fn vad_model() -> Option<PathBuf> {
    let p = crate::data_dir().join("models/silero-vad.bin");
    p.is_file().then_some(p)
}

/// Descobre quando cada pessoa fala no som em que pode haver várias.
/// Se falhar, a reunião ainda pode ser transcrita, só que sem as vozes.
pub fn find_voices(dir: &Path, models: &(PathBuf, PathBuf), progress: impl FnMut(u32)) -> Vec<Turn> {
    let imported = dir.join(crate::import::FILE_NAME);
    let wav = if imported.is_file() { imported } else { dir.join(Source::System.file_name()) };
    voices::separate(&wav, models, progress).unwrap_or_else(|e| {
        eprintln!("{e}");
        vec![]
    })
}

/// Transcreve as duas faixas e devolve a conversa em ordem cronológica.
pub fn run(
    dir: &Path,
    settings: &Settings,
    turns: &[Turn],
    mut progress: impl FnMut(u32),
) -> Result<Vec<Segment>, String> {
    let label = |segs: Vec<WhisperSeg>, speaker: &str| -> Vec<Segment> {
        segs.into_iter()
            .map(|s| Segment {
                start_ms: s.offsets.from,
                end_ms: s.offsets.to,
                speaker: speaker.into(),
                text: s.text.trim().into(),
                ..Default::default()
            })
            .filter(|s| !s.text.is_empty())
            .collect()
    };
    // Som em que pode haver várias pessoas: corta as falas onde a voz muda.
    // Sem vozes separadas, fica como o Whisper cortou.
    let several = |wav: &Path, speaker: &str, progress: &mut dyn FnMut(u32)| -> Result<Vec<Segment>, String> {
        let by_word = !turns.is_empty();
        let segs = transcribe_file(wav, settings, by_word, progress)?;
        Ok(if by_word { split_by_voice(segs, turns, speaker) } else { label(segs, speaker) })
    };
    let imported = dir.join(crate::import::FILE_NAME);
    if imported.is_file() {
        if is_silent(&imported)? {
            return Ok(vec![]);
        }
        return several(&imported, "", &mut progress);
    }

    let mut mic = vec![];
    let mut system = vec![];
    for (i, source) in [Source::System, Source::Mic].into_iter().enumerate() {
        let wav = dir.join(source.file_name());
        if is_silent(&wav)? {
            progress((i as u32 + 1) * 50);
            continue;
        }
        let mut progress = |p: u32| progress(i as u32 * 50 + p / 2);
        match source {
            Source::Mic => mic = label(transcribe_file(&wav, settings, false, progress)?, "me"),
            Source::System => system = several(&wav, "others", &mut progress)?,
        }
    }
    let mut all = drop_echo(mic, &system);
    all.extend(system);
    all.sort_by_key(|s| s.start_ms);
    Ok(all)
}

/// Fala em que só se fecha a linha em um fim de frase ou pausa
const LINE_MS: i64 = 8_000;
/// Acima disto a linha se fecha de qualquer jeito
const MAX_LINE_MS: i64 = 20_000;

/// Monta as falas a partir das palavras, trocando de linha quando a voz muda.
fn split_by_voice(words: Vec<WhisperSeg>, turns: &[Turn], speaker: &str) -> Vec<Segment> {
    let words: Vec<WhisperSeg> = words.into_iter().filter(|w| !w.text.trim().is_empty()).collect();
    let mut voices: Vec<Option<u32>> = words.iter().map(|w| voice_at(turns, &w.offsets)).collect();
    // Pontuação e pedaços sem espaço antes continuam a palavra anterior
    for i in 1..voices.len() {
        if !words[i].text.starts_with(' ') {
            voices[i] = voices[i - 1];
        }
    }
    // Uma palavra curta solta no meio da fala de outra pessoa costuma ser erro de horário
    for i in 1..voices.len().saturating_sub(1) {
        let short = words[i].offsets.to - words[i].offsets.from < 300;
        if short && voices[i - 1] == voices[i + 1] {
            voices[i] = voices[i - 1];
        }
    }
    let mut out: Vec<Segment> = vec![];
    for (w, voice) in words.iter().zip(voices) {
        let Offsets { from, to } = w.offsets;
        if let Some(line) = out.last_mut().filter(|l| l.voice == voice) {
            let length = line.end_ms - line.start_ms;
            let pause = from - line.end_ms > 700 || line.text.ends_with(['.', '?', '!', '…']);
            let glued = !w.text.starts_with(' ');
            if glued || !(length > MAX_LINE_MS || length > LINE_MS && pause) {
                line.text.push_str(&w.text);
                line.end_ms = line.end_ms.max(to);
                continue;
            }
        }
        out.push(Segment {
            start_ms: from,
            end_ms: to,
            speaker: speaker.into(),
            text: w.text.trim_start().into(),
            voice,
            ..Default::default()
        });
    }
    out.iter_mut().for_each(|s| s.text = s.text.trim_end().into());
    out
}

/// A voz que mais fala durante a palavra ou, se nenhuma, a mais próxima dela.
fn voice_at(turns: &[Turn], word: &Offsets) -> Option<u32> {
    // `turns` está em ordem e sem sobreposição
    let first = turns.partition_point(|t| t.end_ms <= word.from);
    let mut spoken: Vec<(u32, i64)> = vec![];
    for t in turns[first..].iter().take_while(|t| t.start_ms < word.to) {
        let ms = t.end_ms.min(word.to) - t.start_ms.max(word.from);
        match spoken.iter_mut().find(|(v, _)| *v == t.voice) {
            Some((_, total)) => *total += ms,
            None => spoken.push((t.voice, ms)),
        }
    }
    let around = [first.checked_sub(1), Some(first)].into_iter().flatten().filter_map(|i| turns.get(i));
    spoken
        .into_iter()
        .max_by_key(|&(_, ms)| ms)
        .map(|(v, _)| v)
        .or_else(|| around.min_by_key(|t| (word.from - t.end_ms).max(t.start_ms - word.to)).map(|t| t.voice))
}

fn is_silent(wav: &Path) -> Result<bool, String> {
    let reader = hound::WavReader::open(wav)
        .map_err(|e| format!("Não consegui abrir {}: {e}", wav.display()))?;
    // ~ -50 dBFS: abaixo disso é só chiado
    Ok(!reader.into_samples::<i16>().flatten().any(|s| s.unsigned_abs() > 100))
}

fn transcribe_file(
    wav: &Path,
    settings: &Settings,
    by_word: bool,
    mut progress: impl FnMut(u32),
) -> Result<Vec<WhisperSeg>, String> {
    let bin = whisper_bin().ok_or("whisper-cli não encontrado. Rode o ./setup.sh.")?;
    if !Path::new(&settings.whisper_model).is_file() {
        return Err(format!("Modelo do Whisper não encontrado: {}", settings.whisper_model));
    }
    // Placa sem memória livre ou driver com problema: tenta a padrão e, por fim, a CPU.
    let mut attempts = vec![Some(0), None];
    if let Some(device) = dedicated_gpu(&bin, wav).filter(|&d| d != 0) {
        attempts.insert(0, Some(device));
    }
    let mut errors: Vec<String> = vec![];
    for device in attempts {
        match whisper(&bin, wav, settings, by_word, device, &mut progress) {
            Ok(s) => return Ok(s),
            Err(e) if errors.contains(&e) => {}
            Err(e) => errors.push(e),
        }
    }
    errors.reverse();
    Err(errors.join("\nAntes, na placa de vídeo: "))
}

/// Número da placa de vídeo dedicada, se houver. O whisper-cli usa a primeira
/// da lista, que em notebooks costuma ser a integrada, bem mais lenta.
fn dedicated_gpu(bin: &Path, wav: &Path) -> Option<u32> {
    // Com um modelo vazio ele lista as placas e sai na hora
    let out = Command::new(bin).args(["-m", "/dev/null", "-f"]).arg(wav).stdin(Stdio::null()).output().ok()?;
    parse_dedicated_gpu(&String::from_utf8_lossy(&out.stderr))
}

/// `uma: 0` indica memória própria, ou seja, placa dedicada.
fn parse_dedicated_gpu(log: &str) -> Option<u32> {
    log.lines()
        .filter(|l| l.contains("| uma: 0 |"))
        .find_map(|l| l.strip_prefix("ggml_vulkan: ")?.split_once(" = ")?.0.trim().parse().ok())
}

fn whisper(
    bin: &Path,
    wav: &Path,
    settings: &Settings,
    by_word: bool,
    device: Option<u32>,
    progress: &mut dyn FnMut(u32),
) -> Result<Vec<WhisperSeg>, String> {
    let out_base = wav.with_extension("whisper");
    let out_json = wav.with_extension("whisper.json");
    let _ = std::fs::remove_file(&out_json);

    let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 8));
    let mut cmd = Command::new(bin);
    cmd.arg("-m").arg(&settings.whisper_model).arg("-f").arg(wav);
    cmd.args(["-l", &settings.language, "-t", &threads.to_string()]);
    // -mc limita o contexto herdado, o que evita o modelo travar repetindo frases
    cmd.args(["-mc", "64", "-sns", "-pp", "-oj"]).arg("-of").arg(&out_base);
    if by_word {
        cmd.args(["-ml", "1", "-sow"]);
    }
    if let Some(vad) = vad_model() {
        cmd.arg("--vad").arg("-vm").arg(vad);
    }
    if !settings.vocabulary.trim().is_empty() {
        cmd.arg("--prompt").arg(settings.vocabulary.trim());
    }
    match device {
        Some(d) => cmd.args(["-dev", &d.to_string()]),
        None => cmd.arg("-ng"),
    };
    crate::recorder::die_with_parent(&mut cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Não consegui iniciar o whisper-cli: {e}"))?;

    let mut tail: Vec<String> = vec![];
    for line in BufReader::new(child.stderr.take().unwrap()).split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line).trim().to_string();
        if let Some(p) = parse_progress(&line) {
            progress(p);
        } else if !line.is_empty() {
            tail.push(line);
            if tail.len() > 4 {
                tail.remove(0);
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err(format!("O whisper-cli falhou ({status}): {}", tail.join(" / ")));
    }
    let raw = std::fs::read(&out_json)
        .map_err(|_| format!("O whisper-cli não gerou resultado: {}", tail.join(" / ")))?;
    let _ = std::fs::remove_file(&out_json);
    // Um caractere cortado entre tokens pode gerar UTF-8 inválido no JSON.
    let out: WhisperOut = serde_json::from_str(&String::from_utf8_lossy(&raw))
        .map_err(|e| format!("Resultado inesperado do whisper-cli: {e}"))?;
    Ok(out.transcription)
}

fn parse_progress(line: &str) -> Option<u32> {
    line.split_once("progress =")?.1.trim().trim_end_matches('%').trim().parse().ok()
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Sem fone, a voz dos outros vaza no microfone e apareceria duas vezes.
/// Descarta o trecho do microfone quando quase todas as palavras dele também
/// foram ditas pelos outros no mesmo momento.
fn drop_echo(mic: Vec<Segment>, system: &[Segment]) -> Vec<Segment> {
    mic.into_iter()
        .filter(|m| {
            let mine = words(&m.text);
            if mine.len() < 4 {
                return true;
            }
            let theirs: HashSet<String> = system
                .iter()
                .filter(|s| s.start_ms < m.end_ms + 1500 && s.end_ms + 1500 > m.start_ms)
                .flat_map(|s| words(&s.text))
                .collect();
            let shared = mine.iter().filter(|w| theirs.contains(*w)).count();
            (shared as f32) < 0.8 * mine.len() as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(start: i64, end: i64, who: &str, text: &str) -> Segment {
        Segment { start_ms: start, end_ms: end, speaker: who.into(), text: text.into(), ..Default::default() }
    }

    #[test]
    fn nomes_sobrevivem_a_nova_transcricao() {
        let named = |start, end, who: &str, name: &str| Segment { name: Some(name.into()), ..seg(start, end, who, "a") };
        let old = [named(0, 5000, "others", "Ana"), named(5000, 9000, "others", "João"), named(0, 9000, "me", "Bia")];
        let mut new = [seg(0, 4000, "others", "b"), seg(4000, 9000, "others", "b"), seg(9500, 9900, "others", "b")];
        keep_names(&mut new, &old);
        assert_eq!(new.each_ref().map(|s| s.who()), ["Ana", "João", "Outros"]);
    }

    #[test]
    fn corta_a_fala_quando_a_voz_muda() {
        let turn = |start_ms, end_ms, voice| Turn { start_ms, end_ms, voice };
        let turns = [turn(0, 1000, 0), turn(1100, 3000, 1), turn(3100, 5000, 0)];
        let word = |from, to, text: &str| WhisperSeg { offsets: Offsets { from, to }, text: text.into() };
        let words = vec![
            word(0, 500, " Subiu"),
            word(500, 1050, " ontem"),
            word(1050, 1060, "?"),
            word(1200, 1800, " Subiu"),
            word(1800, 2900, " sim."),
            word(3020, 3090, " Então"),
            word(3200, 4000, " fechou."),
        ];
        let lines = split_by_voice(words, &turns, "others");
        let got: Vec<_> = lines.iter().map(|s| (s.who().into_owned(), s.text.as_str(), s.start_ms)).collect();
        assert_eq!(
            got,
            [
                ("Voz 1".into(), "Subiu ontem?", 0),
                ("Voz 2".into(), "Subiu sim.", 1200),
                ("Voz 1".into(), "Então fechou.", 3020)
            ]
        );
    }

    #[test]
    fn nome_antigo_vai_so_para_a_voz_em_que_mais_aparece() {
        let named = |start, end, name: &str| Segment { name: Some(name.into()), ..seg(start, end, "others", "a") };
        let voice = |start, end, v| Segment { voice: Some(v), ..seg(start, end, "others", "b") };
        let old = [named(0, 9000, "João"), named(9000, 12_000, "Ana")];
        let mut new = [voice(0, 6000, 0), voice(6000, 9000, 1), voice(9000, 12_000, 2), voice(12_000, 13_000, 0)];
        keep_names(&mut new, &old);
        assert_eq!(new.each_ref().map(|s| s.who()), ["João", "Voz 2", "Ana", "João"]);
        // Com as vozes já separadas, vale o que a pessoa disse em cada fala
        let mut again = new.clone().map(|s| Segment { name: None, ..s });
        new[0].name = Some("Bia".into());
        keep_names(&mut again, &new);
        assert_eq!(again.each_ref().map(|s| s.who()), ["Bia", "Voz 2", "Ana", "João"]);
    }

    #[test]
    fn le_progresso() {
        let l = "whisper_print_progress_callback: progress =  45%";
        assert_eq!(parse_progress(l), Some(45));
        assert_eq!(parse_progress("whisper_init: ok"), None);
    }

    #[test]
    fn prefere_a_placa_dedicada() {
        let intel = "ggml_vulkan: 0 = Intel(R) Graphics (ARL) (Intel open-source Mesa driver) | uma: 1 | fp16: 1";
        let nvidia = "ggml_vulkan: 1 = NVIDIA GeForce RTX 5070 Laptop GPU (NVIDIA) | uma: 0 | fp16: 1";
        assert_eq!(parse_dedicated_gpu(&format!("ggml_vulkan: Found 2 Vulkan devices:\n{intel}\n{nvidia}\n")), Some(1));
        assert_eq!(parse_dedicated_gpu(intel), None);
    }

    #[test]
    fn descarta_so_o_eco() {
        let sys = [seg(1000, 4000, "others", "A gente sobe o deploy na sexta de manhã.")];
        let mic = vec![
            seg(1200, 4100, "me", "a gente sobe o deploy na sexta de manhã"),
            seg(1200, 4100, "me", "Prefiro deixar para segunda, sexta é arriscado"),
            seg(60_000, 63_000, "me", "a gente sobe o deploy na sexta de manhã"),
            seg(3000, 3500, "me", "na sexta"),
        ];
        let kept = drop_echo(mic, &sys);
        assert_eq!(kept.iter().map(|s| s.start_ms).collect::<Vec<_>>(), [1200, 60_000, 3000]);
        assert!(kept[0].text.starts_with("Prefiro"));
    }
}
