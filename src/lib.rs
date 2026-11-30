//! eVoiceOver: 채팅 텍스트 → 로컬 Ollama → 로컬 TTS → 브라우저 음성 전달.

pub mod access;
pub mod auth;
pub mod config;
pub mod db;
pub mod llm;
pub mod ollama;
pub mod pipeline;
pub mod server;
pub mod supertonic;
pub mod textnorm;
pub mod tts;
pub mod weather;
pub mod websearch;
pub mod ws;
