# Ata

App nativo para Linux, em Rust com GTK 4 e libadwaita, que grava suas reuniões (Meet, Zoom, Teams, Slack, qualquer coisa que toque som),
transcreve e escreve a ata. Tudo roda na sua máquina.

## Instalar no CachyOS

```bash
./setup.sh
```

O script instala os pacotes, compila o whisper.cpp com Vulkan, baixa os modelos e instala o app no menu.
São vários gigabytes de download na primeira vez. Variáveis para trocar os modelos:

```bash
OLLAMA_MODEL=qwen3:4b WHISPER_MODEL=small ./setup.sh
```

Se trocar os modelos assim, escolha os mesmos em Configurações dentro do app.

Em outra distro: instale Rust 1.92+, GTK 4.12+, libadwaita 1.5+, `parec`/`pacat`/`pactl`, `notify-send`, `ffmpeg`,
`whisper-cli` e Ollama, e rode `cargo build --release`. O programa fica em `target/release/ata`.

## Usar

1. Abra a chamada e clique em **Gravar reunião**.
2. Confira se as duas barras se mexem: **Você** (microfone) e **Outros** (som do computador).
3. Ao terminar, **Parar gravação**. A transcrição e a ata aparecem sozinhas.

Já tem a gravação? Clique em **Importar áudio** e escolha o arquivo: mp3, m4a, ogg, wav, vídeo e o que mais o
`ffmpeg` abrir. A ata sai igual, mas ali você também é só uma das vozes, e a data usada é a do arquivo.

As pessoas são separadas pelo som da voz e aparecem como **Voz 1**, **Voz 2** etc. Na aba **Transcrição**, clique em uma fala para ouvi-la e no nome acima dela para dizer quem falou. Dá para aplicar o
nome só a ela, às seguintes da mesma pessoa ou a todas. Depois, **Refazer resumo** usa os nomes na ata.
A separação erra quando duas pessoas falam ao mesmo tempo ou têm vozes parecidas, e pode dividir uma pessoa em duas
vozes: dê o mesmo nome às duas. Reuniões antigas ganham as vozes com **Transcrever de novo**.

Com placa NVIDIA e os pacotes `cuda` e `cudnn`, a separação roda na placa; sem eles, na CPU, com o mesmo resultado. Na
primeira vez, a placa leva cerca de um minuto se preparando, parada em 0%.

- **Use fone.** Sem ele, a voz dos outros entra no seu microfone. O app descarta as repetições óbvias, não todas.
- **O mudo do Meet não vale aqui.** O app continua ouvindo seu microfone; use "Pausar meu microfone".
- **"Outros" é todo som do computador**, incluindo música e notificações.
- **Avise que está gravando.**
- Para um atalho global, associe `~/.local/bin/ata --toggle` a uma tecla nas configurações do GNOME ou KDE.
- No GNOME, o ícone na bandeja precisa da extensão AppIndicator. O app funciona sem ela.

## Privacidade

- O endereço do Ollama só pode ser `localhost`, e os modelos `cloud` do Ollama são recusados.
- Áudio, transcrições e banco ficam em `~/.local/share/ata`, com acesso só do seu usuário, sem criptografia.
- A internet só é usada pelo `setup.sh`.
- Cada hora de reunião ocupa cerca de 230 MB de áudio. Dá para apagar o áudio após transcrever, em Configurações.

## Desenvolver

```bash
cargo run
cargo test
```

| Arquivo | O que faz |
| --- | --- |
| `src/player.rs` | Toca o trecho de uma fala com o `pacat` |
| `src/recorder.rs` | Captura das duas faixas com `parec` |
| `src/import.rs` | Converte arquivos importados com o `ffmpeg` |
| `src/transcribe.rs` | Chama o `whisper-cli` e intercala as falas |
| `src/voices.rs` | Separa as vozes com os modelos pyannote e CAM++, com CUDA ou na CPU |
| `src/summarize.rs` | Prompts, divisão de reuniões longas e Ollama |
| `src/db.rs` | SQLite e busca |
| `src/engine.rs` | Gravação em curso, fila e diagnóstico; não conhece a interface |
| `src/export.rs` | Ata em Markdown |
| `src/tray.rs` | Ícone na bandeja |
| `src/ui/` | Interface em GTK 4 |
