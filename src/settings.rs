use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Settings {
    pub whisper_model: String,
    /// Código do idioma ("pt", "en"...) ou "auto"
    pub language: String,
    /// Nomes e siglas que o Whisper costuma errar
    pub vocabulary: String,
    pub ollama_url: String,
    pub ollama_model: String,
    /// Janela de contexto em tokens; maior = mais VRAM
    pub context_tokens: u32,
    /// Apaga o áudio depois que a transcrição fica pronta
    pub delete_audio: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let model = crate::data_dir().join("models/ggml-large-v3-turbo-q5_0.bin");
        Self {
            whisper_model: model.to_string_lossy().into(),
            language: "pt".into(),
            vocabulary: String::new(),
            ollama_url: "http://127.0.0.1:11434".into(),
            ollama_model: "qwen3:8b".into(),
            context_tokens: 8192,
            delete_audio: false,
        }
    }
}
