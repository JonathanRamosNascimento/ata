#!/usr/bin/env bash
# Instala a Ata no CachyOS/Arch. Pode rodar de novo à vontade: o que já está pronto é pulado.
set -euo pipefail
cd "$(dirname "$(readlink -f "$0")")"

WHISPER_TAG="${WHISPER_TAG:-v1.9.5}"
WHISPER_MODEL="${WHISPER_MODEL:-large-v3-turbo-q5_0}"
OLLAMA_MODEL="${OLLAMA_MODEL:-qwen3:8b}"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}/ata"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}"

step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
die() { printf '\033[31mErro:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -ne 0 ] || die "rode sem sudo; o script pede a senha quando precisar."
command -v pacman >/dev/null || die "este script usa o pacman. Em outra distro, siga a lista do README."

step "Pacotes do sistema"
pkgs=(base-devel git cmake curl gtk4 libadwaita libpulse libnotify ffmpeg
      xdg-user-dirs vulkan-headers vulkan-icd-loader shaderc spirv-headers)
command -v cargo >/dev/null || pkgs+=(rust)
if ! command -v ollama >/dev/null; then
  # A versão com CUDA é um download grande, mas é bem mais rápida em placa NVIDIA
  if [ -e /proc/driver/nvidia/version ]; then pkgs+=(ollama-cuda); else pkgs+=(ollama); fi
fi
# O cuDNN permite separar as vozes na placa; sem ele, a Ata usa a CPU
if [ -e /proc/driver/nvidia/version ]; then pkgs+=(cuda cudnn); fi
sudo pacman -S --needed "${pkgs[@]}"

mkdir -p "$DATA/bin" "$DATA/models"
chmod 700 "$DATA"

step "whisper.cpp $WHISPER_TAG com aceleração Vulkan"
if [ "$(cat "$DATA/bin/.whisper-tag" 2>/dev/null || true)" != "$WHISPER_TAG" ]; then
  src="$(mktemp -d)"
  trap 'rm -rf "$src"' EXIT
  git clone --depth 1 --branch "$WHISPER_TAG" https://github.com/ggml-org/whisper.cpp "$src/w"
  cmake -S "$src/w" -B "$src/b" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
    -DGGML_VULKAN=ON -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF
  cmake --build "$src/b" -j"$(nproc)" --target whisper-cli
  install -m755 "$src/b/bin/whisper-cli" "$DATA/bin/whisper-cli"
  # O repositório já traz o Silero VAD convertido, que filtra trechos sem fala
  vad="$(find "$src/w/models" -name 'for-tests-silero-*-ggml.bin' | sort -V | tail -1)"
  if [ -n "$vad" ]; then install -m644 "$vad" "$DATA/models/silero-vad.bin"; fi
  echo "$WHISPER_TAG" > "$DATA/bin/.whisper-tag"
else
  echo "já instalado"
fi

step "Modelo do Whisper ($WHISPER_MODEL)"
model="$DATA/models/ggml-$WHISPER_MODEL.bin"
if [ ! -s "$model" ]; then
  curl -fL --retry 3 -C - -o "$model.part" \
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$WHISPER_MODEL.bin"
  mv "$model.part" "$model"
else
  echo "já baixado"
fi

step "Modelos que separam as vozes"
# fetch <destino> <sha256> <url>: só instala se o conteúdo for o esperado
fetch() {
  curl -fL --retry 3 -o "$1.part" "$3"
  echo "$2  $1.part" | sha256sum -c --quiet - || { rm -f "$1.part"; die "download corrompido: $3"; }
  mv "$1.part" "$1"
}
voices="https://github.com/k2-fsa/sherpa-onnx/releases/download"
if [ ! -s "$DATA/models/voice-segmentation.onnx" ]; then
  fetch "$DATA/models/voice-segmentation.tar.bz2" 24615ee884c897d9d2ba09bb4d30da6bb1b15e685065962db5b02e76e4996488 \
    "$voices/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2"
  tar -xjOf "$DATA/models/voice-segmentation.tar.bz2" \
    sherpa-onnx-pyannote-segmentation-3-0/model.onnx > "$DATA/models/voice-segmentation.onnx.part"
  mv "$DATA/models/voice-segmentation.onnx.part" "$DATA/models/voice-segmentation.onnx"
  rm "$DATA/models/voice-segmentation.tar.bz2"
fi
if [ ! -s "$DATA/models/voice-embedding.onnx" ]; then
  fetch "$DATA/models/voice-embedding.onnx" 53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b \
    "$voices/speaker-recongition-models/3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx"
fi

step "Ollama e modelo de resumo ($OLLAMA_MODEL)"
curl -fs http://127.0.0.1:11434/api/version >/dev/null 2>&1 || sudo systemctl enable --now ollama
for _ in $(seq 20); do
  curl -fs http://127.0.0.1:11434/api/version >/dev/null 2>&1 && break
  sleep 1
done
ollama pull "$OLLAMA_MODEL"

step "Compilando a Ata"
cargo build --release --locked --target-dir target
install -Dm755 target/release/ata "$HOME/.local/bin/ata"
install -Dm644 data/icon.png "$APPS/icons/hicolor/512x512/apps/ata.png"
mkdir -p "$APPS/applications"
rm -f "$APPS/applications/ata.desktop" # nome usado pela versão antiga, em Tauri
cat > "$APPS/applications/br.com.jonathanramos.ata.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Ata
Comment=Grava, transcreve e resume reuniões nesta máquina
Exec="$HOME/.local/bin/ata"
Icon=ata
Categories=Office;AudioVideo;
StartupWMClass=br.com.jonathanramos.ata
Actions=toggle;

[Desktop Action toggle]
Name=Gravar ou parar
Exec="$HOME/.local/bin/ata" --toggle
DESKTOP

step "Pronto"
echo "Abra a Ata pelo menu de aplicativos ou rode: ~/.local/bin/ata"
