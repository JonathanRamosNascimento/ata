//! Separação de vozes: descobre, só pelo som, quando cada pessoa fala.
//!
//! 1. O modelo de segmentação (pyannote) ouve janelas de 10 s e diz quais das
//!    até 3 vozes de cada janela estão ativas a cada instante.
//! 2. O modelo de voz transforma cada uma dessas vozes em um vetor.
//! 3. Vetores parecidos são agrupados: cada grupo é uma pessoa da reunião.

use rustfft::{num_complex::Complex, FftPlanner};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
// Registra o CUDA entre os lugares onde o tract sabe rodar
use tract_cuda as _;
use tract_onnx::prelude::*;

const RATE: usize = 16_000;
const WINDOW: usize = 10 * RATE;
const STEP: usize = RATE * 5 / 2;
/// Amostras por quadro do modelo de segmentação
const FRAME: usize = 270;
/// Vozes ativas em cada classe que o modelo de segmentação responde
const CLASSES: [&[usize]; 7] = [&[], &[0], &[1], &[2], &[0, 1], &[0, 2], &[1, 2]];
const MELS: usize = 80;
/// Quadros de 10 ms que o modelo de voz recebe de cada vez
const VOICE_FRAMES: usize = 200;
/// Fala mais curta que isto (em amostras) não identifica ninguém sozinha
const RELIABLE: usize = RATE * 3 / 2;
/// Semelhança mínima para dois grupos serem a mesma pessoa
const SAME_VOICE: f32 = 0.5;
/// Quem fala menos que isto na reunião inteira é juntado à voz mais parecida
const MIN_VOICE: usize = 3 * RATE;

/// Intervalo em que uma voz fala. As vozes são numeradas por ordem de entrada.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Turn {
    pub start_ms: i64,
    pub end_ms: i64,
    pub voice: u32,
}

fn model(name: &str) -> Option<PathBuf> {
    let p = crate::data_dir().join("models").join(name);
    p.is_file().then_some(p)
}

/// Modelos de segmentação e de voz, se instalados
pub fn models() -> Option<(PathBuf, PathBuf)> {
    Some((model("voice-segmentation.onnx")?, model("voice-embedding.onnx")?))
}

/// Onde os modelos rodam
#[derive(Clone, Copy, PartialEq)]
enum Device {
    Cpu,
    /// Placa NVIDIA, com CUDA e cuDNN instalados
    Cuda,
}

/// Modelo com entrada de tamanho fixo, que recebe vários itens de uma vez
struct Model {
    plan: Box<dyn Runnable>,
    batch: usize,
    shape: [usize; 2],
}

impl Model {
    fn load(path: &Path, shape: [usize; 2], device: Device, batch: usize) -> TractResult<Self> {
        // Na CPU, o paralelismo vem de várias threads com um item cada
        let (runtime, batch) = if device == Device::Cuda { ("cuda", batch) } else { ("default", 1) };
        let model = tract_onnx::onnx()
            // Os tamanhos anotados no arquivo são genéricos e conflitam com o fixado aqui
            .with_ignore_value_info(true)
            .with_ignore_output_shapes(true)
            .model_for_path(path)?
            .with_input_fact(0, f32::fact([batch, shape[0], shape[1]]).into())?
            .into_typed()?
            .into_decluttered()?;
        let runtime = runtime_for_name(runtime)?.ok_or_else(|| TractError::msg("sem suporte a CUDA"))?;
        Ok(Model { plan: runtime.prepare(model)?, batch, shape })
    }

    /// Uma resposta por item, na mesma ordem
    fn run(&self, items: &[&[f32]]) -> TractResult<Vec<Vec<f32>>> {
        let mut answers = vec![];
        for items in items.chunks(self.batch) {
            let mut input = items.concat();
            input.resize(self.batch * self.shape[0] * self.shape[1], 0.0);
            let input = Tensor::from_shape(&[self.batch, self.shape[0], self.shape[1]], &input)?;
            let out = self.plan.run(tvec!(input.into()))?;
            let out: Vec<f32> = out[0].to_plain_array_view::<f32>()?.iter().copied().collect();
            answers.extend(out.chunks(out.len() / self.batch).take(items.len()).map(<[f32]>::to_vec));
        }
        Ok(answers)
    }
}

/// Uma das vozes de uma janela
struct Piece {
    window: usize,
    /// Quadros da janela em que ela está ativa
    active: Vec<bool>,
    /// Amostras em que ela fala sozinha
    alone: usize,
    embedding: Vec<f32>,
}

/// Argumento com que o app se chama para separar as vozes na placa de vídeo
pub const GPU_ARG: &str = "--separate-voices";

/// Separa as vozes na placa NVIDIA, se der, ou na CPU.
pub fn separate(wav: &Path, mut progress: impl FnMut(u32)) -> Result<Vec<Turn>, String> {
    on_gpu(wav, &mut progress).or_else(|e| {
        eprintln!("Vozes separadas na CPU: {e}");
        separate_on(Device::Cpu, wav, progress)
    })
}

/// Em um processo à parte: ao terminar, ele devolve a memória da placa e a deixa
/// dormir, o que não aconteceria com o app aberto na bandeja.
fn on_gpu(wav: &Path, progress: &mut dyn FnMut(u32)) -> Result<Vec<Turn>, String> {
    // Vale mesmo que o arquivo do app tenha sido trocado por uma versão nova
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg(GPU_ARG).arg(wav).stdin(Stdio::null()).stdout(Stdio::piped());
    crate::recorder::die_with_parent(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut turns = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok) {
        if let Some(p) = line.strip_prefix("progress ").and_then(|p| p.parse().ok()) {
            progress(p);
        } else if let Some(t) = line.strip_prefix("turns ") {
            turns = serde_json::from_str(t).ok();
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    turns.filter(|_| status.success()).ok_or_else(|| "a placa de vídeo não pôde ser usada".into())
}

/// O lado do processo à parte. Devolve o código de saída.
pub fn gpu_process(wav: &Path) -> i32 {
    let result = separate_on(Device::Cuda, wav, |p| println!("progress {p}"));
    match result.and_then(|t| serde_json::to_string(&t).map_err(|e| e.to_string())) {
        Ok(turns) => {
            println!("turns {turns}");
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn separate_on(device: Device, wav: &Path, mut progress: impl FnMut(u32)) -> Result<Vec<Turn>, String> {
    let (segmentation, embedding) = models().ok_or("Faltam os modelos de voz. Rode o ./setup.sh.")?;
    let audio: Vec<f32> = hound::WavReader::open(wav)
        .map_err(|e| format!("Não consegui abrir {}: {e}", wav.display()))?
        .into_samples::<i16>()
        .flatten()
        .map(|s| s as f32 / 32768.0)
        .collect();
    let audio = audio.as_slice();
    let fail = |e: TractError| format!("Não consegui separar as vozes: {e:#}");
    let segmentation = Model::load(&segmentation, [1, WINDOW], device, 16).map_err(fail)?;
    let embedding = Model::load(&embedding, [VOICE_FRAMES, MELS], device, 32).map_err(fail)?;
    let mel = Mel::new();

    let windows = audio.len().saturating_sub(WINDOW).div_ceil(STEP) + 1;
    let threads = match device {
        Device::Cpu => std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 8)),
        Device::Cuda => 1,
    };
    let batch = segmentation.batch;
    let next = AtomicUsize::new(0);
    let (done, finished) = std::sync::mpsc::channel();
    let work = |done: std::sync::mpsc::Sender<usize>| -> TractResult<Vec<Piece>> {
        let mut out = vec![];
        loop {
            let first = next.fetch_add(batch, Ordering::Relaxed);
            if first >= windows {
                return Ok(out);
            }
            let group = first..(first + batch).min(windows);
            let count = group.len();
            out.extend(listen(audio, group, &segmentation, &embedding, &mel)?);
            let _ = done.send(count);
        }
    };
    let mut pieces = std::thread::scope(|s| {
        let running: Vec<_> = (0..threads)
            .map(|_| {
                let done = done.clone();
                s.spawn(|| work(done))
            })
            .collect();
        drop(done);
        let mut heard = 0;
        for count in finished {
            heard += count;
            progress((heard * 100 / windows) as u32);
        }
        running
            .into_iter()
            .map(|t| t.join().unwrap_or_else(|_| Err(TractError::msg("falha interna"))))
            .collect::<TractResult<Vec<_>>>()
    })
    .map_err(fail)?
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    pieces.sort_by_key(|p| p.window);
    // As janelas se sobrepõem: em média, cada instante é ouvido esta quantidade de vezes
    let coverage = (windows * WINDOW) as f32 / audio.len().max(1) as f32;
    let voices = group(&pieces, (MIN_VOICE as f32 * coverage) as usize);
    Ok(turns(&pieces, &voices, audio.len() / FRAME + 1))
}

/// Encontra as vozes de cada janela.
fn listen(
    audio: &[f32],
    windows: Range<usize>,
    segmentation: &Model,
    embedding: &Model,
    mel: &Mel,
) -> TractResult<Vec<Piece>> {
    let mut chunks: Vec<(usize, Vec<f32>)> = vec![];
    for window in windows {
        let start = window * STEP;
        let mut chunk = audio[start.min(audio.len())..(start + WINDOW).min(audio.len())].to_vec();
        chunk.resize(WINDOW, 0.0);
        if chunk.iter().any(|s| s.abs() >= 0.003) {
            chunks.push((window, chunk));
        }
    }
    let scores = segmentation.run(&chunks.iter().map(|(_, c)| c.as_slice()).collect::<Vec<_>>())?;

    let mut pieces = vec![];
    // Blocos de espectro de cada voz, para o modelo de voz receber todos juntos
    let mut blocks: Vec<Vec<f32>> = vec![];
    let mut owners = vec![];
    for ((window, chunk), scores) in chunks.iter().zip(scores) {
        let frames: Vec<&[usize]> = scores
            .chunks(CLASSES.len())
            .map(|f| CLASSES[(0..f.len()).max_by(|&a, &b| f[a].total_cmp(&f[b])).unwrap()])
            .collect();
        for voice in 0..3 {
            let mut alone = vec![];
            for (i, _) in frames.iter().enumerate().filter(|(_, f)| **f == [voice]) {
                alone.extend_from_slice(&chunk[i * FRAME..((i + 1) * FRAME).min(WINDOW)]);
            }
            if alone.len() < RATE / 4 {
                continue;
            }
            for block in voice_blocks(&alone, mel) {
                blocks.push(block);
                owners.push(pieces.len());
            }
            pieces.push(Piece {
                window: *window,
                active: frames.iter().map(|f| f.contains(&voice)).collect(),
                alone: alone.len(),
                embedding: vec![],
            });
        }
    }
    let vectors = embedding.run(&blocks.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
    for (owner, vector) in owners.into_iter().zip(vectors) {
        add(&mut pieces[owner].embedding, &unit(vector));
    }
    for p in &mut pieces {
        p.embedding = unit(std::mem::take(&mut p.embedding));
    }
    Ok(pieces)
}

/// O espectro da fala em blocos do tamanho que o modelo de voz espera.
fn voice_blocks(audio: &[f32], mel: &Mel) -> Vec<Vec<f32>> {
    let mut features = mel.features(audio);
    // O tamanho é fixo: o que é curto se repete
    let real = features.len();
    let blocks = (real as f32 / VOICE_FRAMES as f32).round().max(1.0) as usize;
    for i in real..blocks * VOICE_FRAMES {
        features.push(features[i % real]);
    }
    features.as_chunks::<VOICE_FRAMES>().0.iter().map(|b| b.as_flattened().to_vec()).collect()
}

fn add(sum: &mut Vec<f32>, v: &[f32]) {
    sum.resize(v.len(), 0.0);
    sum.iter_mut().zip(v).for_each(|(s, x)| *s += x);
}

fn unit(mut v: Vec<f32>) -> Vec<f32> {
    let norm = dot(&v, &v).sqrt().max(1e-9);
    v.iter_mut().for_each(|x| *x /= norm);
    v
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Diz de que pessoa é cada voz, por agrupamento hierárquico (média).
fn group(pieces: &[Piece], min_voice: usize) -> Vec<usize> {
    let mut reliable: Vec<usize> = (0..pieces.len()).filter(|&i| pieces[i].alone >= RELIABLE).collect();
    if reliable.is_empty() {
        reliable = (0..pieces.len()).collect();
    }
    let n = reliable.len();
    let mut sim: Vec<Vec<f32>> = reliable
        .iter()
        .map(|&a| reliable.iter().map(|&b| dot(&pieces[a].embedding, &pieces[b].embedding)).collect())
        .collect();
    let mut members: Vec<Vec<usize>> = reliable.iter().map(|&i| vec![i]).collect();
    let best = |sim: &[Vec<f32>], members: &[Vec<usize>], i: usize| {
        (0..n).filter(|&j| j != i && !members[j].is_empty()).max_by(|&a, &b| sim[i][a].total_cmp(&sim[i][b]))
    };
    let mut nearest: Vec<Option<usize>> = (0..n).map(|i| best(&sim, &members, i)).collect();
    while let Some((a, b)) = (0..n)
        .filter(|&i| !members[i].is_empty())
        .filter_map(|i| Some((i, nearest[i]?)))
        .max_by(|x, y| sim[x.0][x.1].total_cmp(&sim[y.0][y.1]))
        .filter(|&(a, b)| sim[a][b] >= SAME_VOICE)
    {
        let (wa, wb) = (members[a].len() as f32, members[b].len() as f32);
        for j in 0..n {
            let s = (sim[a][j] * wa + sim[b][j] * wb) / (wa + wb);
            sim[a][j] = s;
            sim[j][a] = s;
        }
        let moved = std::mem::take(&mut members[b]);
        members[a].extend(moved);
        for (i, near) in nearest.iter_mut().enumerate() {
            if i == a || *near == Some(a) || *near == Some(b) {
                *near = best(&sim, &members, i);
            }
        }
    }
    members.retain(|m| !m.is_empty());

    let speech = |m: &Vec<usize>| m.iter().map(|&i| pieces[i].alone).sum::<usize>();
    let longest = members.iter().map(speech).max().unwrap_or(0);
    members.retain(|m| speech(m) >= min_voice.min(longest));
    let centers: Vec<Vec<f32>> = members
        .iter()
        .map(|m| {
            let mut sum = vec![];
            m.iter().for_each(|&i| add(&mut sum, &pieces[i].embedding));
            unit(sum)
        })
        .collect();
    let closest = |p: &Piece| {
        let s = |c: usize| dot(&centers[c], &p.embedding);
        (0..centers.len()).max_by(|&a, &b| s(a).total_cmp(&s(b))).unwrap_or(0)
    };
    pieces.iter().map(closest).collect()
}

/// Junta o que as janelas sobrepostas ouviram em uma única linha do tempo.
fn turns(pieces: &[Piece], voices: &[usize], frames: usize) -> Vec<Turn> {
    let count = voices.iter().max().map_or(0, |v| v + 1);
    let mut votes = vec![0u8; frames * count];
    for (p, v) in pieces.iter().zip(voices) {
        let start = p.window * STEP / FRAME;
        for i in (0..p.active.len()).filter(|&i| p.active[i] && start + i < frames) {
            votes[(start + i) * count + v] += 1;
        }
    }
    let ms = |frame: usize| (frame * FRAME * 1000 / RATE) as i64;
    let mut out: Vec<Turn> = vec![];
    let mut order: Vec<usize> = vec![];
    for (i, f) in votes.chunks(count.max(1)).enumerate() {
        let Some(v) = (0..f.len()).max_by_key(|&v| f[v]).filter(|&v| f[v] > 0) else { continue };
        let voice = order.iter().position(|&o| o == v).unwrap_or_else(|| {
            order.push(v);
            order.len() - 1
        }) as u32;
        match out.last_mut() {
            Some(t) if t.voice == voice && t.end_ms == ms(i) => t.end_ms = ms(i + 1),
            _ => out.push(Turn { start_ms: ms(i), end_ms: ms(i + 1), voice }),
        }
    }
    out
}

/// Espectro em escala mel como o Kaldi calcula, que é o que o modelo de voz espera
struct Mel {
    fft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    filters: Vec<Vec<f32>>,
}

impl Mel {
    const SIZE: usize = 400;
    const HOP: usize = 160;
    const FFT: usize = 512;

    fn new() -> Self {
        let mel = |hz: f32| 1127.0 * (1.0 + hz / 700.0).ln();
        let (low, high) = (mel(20.0), mel(RATE as f32 / 2.0));
        let width = (high - low) / (MELS + 1) as f32;
        let filters = (0..MELS)
            .map(|m| {
                let center = low + (m + 1) as f32 * width;
                (0..Self::FFT / 2)
                    .map(|k| {
                        let f = mel((k * RATE) as f32 / Self::FFT as f32);
                        (1.0 - (f - center).abs() / width).max(0.0)
                    })
                    .collect()
            })
            .collect();
        let step = std::f32::consts::TAU / (Self::SIZE - 1) as f32;
        Mel {
            fft: FftPlanner::new().plan_fft_forward(Self::FFT),
            window: (0..Self::SIZE).map(|i| 0.54 - 0.46 * (step * i as f32).cos()).collect(),
            filters,
        }
    }

    fn features(&self, audio: &[f32]) -> Vec<[f32; MELS]> {
        let mut out: Vec<[f32; MELS]> = vec![];
        for frame in audio.windows(Self::SIZE).step_by(Self::HOP) {
            let mean = frame.iter().sum::<f32>() / Self::SIZE as f32;
            let s = |i: usize| (frame[i] - mean) * 32768.0;
            let mut buf = vec![Complex::default(); Self::FFT];
            for i in 0..Self::SIZE {
                buf[i].re = (s(i) - 0.97 * s(i.saturating_sub(1))) * self.window[i];
            }
            self.fft.process(&mut buf);
            let power: Vec<f32> = buf[..Self::FFT / 2].iter().map(|c| c.norm_sqr()).collect();
            out.push(std::array::from_fn(|m| dot(&self.filters[m], &power).max(f32::EPSILON).ln()));
        }
        for m in 0..MELS {
            let mean = out.iter().map(|f| f[m]).sum::<f32>() / out.len() as f32;
            out.iter_mut().for_each(|f| f[m] -= mean);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(window: usize, embedding: [f32; 2], active: std::ops::Range<usize>) -> Piece {
        let active: Vec<bool> = (0..100).map(|i| active.contains(&i)).collect();
        Piece { window, alone: 2 * RATE, active, embedding: unit(embedding.to_vec()) }
    }

    #[test]
    fn agrupa_vozes_parecidas_e_monta_a_linha_do_tempo() {
        let pieces = [
            piece(0, [1.0, 0.1], 0..50),
            piece(0, [0.0, 1.0], 50..100),
            piece(1, [0.1, 1.0], 0..20),
            piece(1, [1.0, 0.0], 20..100),
        ];
        let voices = group(&pieces, 0);
        assert_eq!(voices[0], voices[3]);
        assert_eq!(voices[1], voices[2]);
        assert_ne!(voices[0], voices[1]);
        let got: Vec<u32> = turns(&pieces, &voices, 400).iter().map(|t| t.voice).collect();
        assert_eq!(got, [0, 1, 1, 0]);
        assert!(turns(&[], &[], 10).is_empty());
    }
}
