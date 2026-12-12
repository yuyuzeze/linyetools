//! Audio page diagnostics: record system audio to a WAV file, and recognize a WAV file with the
//! realtime engine. Neither touches the meeting pipeline.

use crate::state::AppState;
use kiku_audio::capture::{Capture, Source};
use kiku_audio::wav::{read_16k_mono, WavWriter};
use kiku_core::time::now_local;
use kiku_core::TranscriptUpdateKind;
use kiku_speech::ModelPurpose;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const SAMPLE_RATE: f64 = 16_000.0;

pub struct WavCapture {
    capture: Capture,
    writer: Arc<Mutex<Option<WavWriter>>>,
    samples: Arc<AtomicU64>,
    path: PathBuf,
    started: Instant,
}

/// Last capture state, kept after stopping so the page can show where the file went.
#[derive(Default)]
pub struct WavTool {
    running: Option<WavCapture>,
    last_path: Option<PathBuf>,
    last_seconds: f64,
    error: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WavStatus {
    capturing: bool,
    path: Option<String>,
    seconds: f64,
    elapsed_ms: u64,
    error: String,
}

impl WavTool {
    fn status(&mut self) -> WavStatus {
        // A device failure ends the capture thread; surface it as an error and finish the file.
        if self.running.as_ref().is_some_and(|c| c.capture.is_finished()) {
            let _ = self.finish();
        }
        match &self.running {
            Some(c) => WavStatus {
                capturing: true,
                path: Some(c.path.display().to_string()),
                seconds: c.samples.load(Ordering::Relaxed) as f64 / SAMPLE_RATE,
                elapsed_ms: c.started.elapsed().as_millis() as u64,
                error: self.error.clone(),
            },
            None => WavStatus {
                capturing: false,
                path: self.last_path.as_ref().map(|p| p.display().to_string()),
                seconds: self.last_seconds,
                elapsed_ms: 0,
                error: self.error.clone(),
            },
        }
    }

    fn finish(&mut self) -> Result<(), String> {
        let Some(c) = self.running.take() else { return Ok(()) };
        let device = c.capture.stop();
        let writer = c.writer.lock().unwrap_or_else(|p| p.into_inner()).take();
        let written = writer.map(|w| w.finish()).transpose();
        self.last_path = Some(c.path);
        self.last_seconds = c.samples.load(Ordering::Relaxed) as f64 / SAMPLE_RATE;
        if let Err(e) = device.and(written.map(|_| ())) {
            self.error = e.to_string();
            return Err(self.error.clone());
        }
        Ok(())
    }
}

fn lock(state: &AppState) -> std::sync::MutexGuard<'_, WavTool> {
    state.wav_tool.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn start(state: &AppState) -> Result<WavStatus, String> {
    let mut tool = lock(state);
    if tool.running.is_some() {
        return Ok(tool.status());
    }
    tool.error.clear();
    let dir = state.storage_options.resolve_output_root().join("_audio_tests");
    let path = dir.join(format!("system-audio_{}.wav", now_local().format("%Y%m%d_%H%M%S")));
    let writer = Arc::new(Mutex::new(Some(WavWriter::create(&path).map_err(|e| e.to_string())?)));
    let samples = Arc::new(AtomicU64::new(0));
    let (w, n) = (writer.clone(), samples.clone());
    let capture = Capture::start(Source::System, move |pcm| {
        if let Some(writer) = w.lock().unwrap_or_else(|p| p.into_inner()).as_mut()
            && writer.write(pcm).is_ok()
        {
            n.fetch_add(pcm.len() as u64, Ordering::Relaxed);
        }
    });
    let capture = match capture {
        Ok(c) => c,
        Err(e) => {
            // Drop the empty file the writer created.
            if let Some(w) = writer.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = w.finish();
            }
            let _ = std::fs::remove_file(&path);
            return Err(e.to_string());
        }
    };
    tool.running = Some(WavCapture { capture, writer, samples, path, started: Instant::now() });
    Ok(tool.status())
}

pub fn status(state: &AppState) -> WavStatus {
    lock(state).status()
}

pub fn stop(state: &AppState) -> WavStatus {
    let mut tool = lock(state);
    let _ = tool.finish();
    tool.status()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecognizedLine {
    start_ms: u64,
    end_ms: u64,
    text: String,
}

/// Recognizes a 16 kHz mono 16-bit WAV with the realtime engine and model.
pub async fn recognize(state: &AppState, path: &str, language: &str) -> Result<Vec<RecognizedLine>, String> {
    let path = PathBuf::from(path.trim().trim_matches('"'));
    if !path.is_file() {
        return Err(format!("找不到文件：{}", path.display()));
    }
    let pcm = tokio::task::spawn_blocking(move || read_16k_mono(&path))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    if pcm.is_empty() {
        return Err("WAV 文件没有音频数据。".into());
    }
    let options = state.speech_options.for_language(language, ModelPurpose::WavRecognition);
    let mut recognizer = (state.recognizer_factory)(&options);
    let result = async {
        recognizer.initialize(&options).await.map_err(|e| e.to_string())?;
        recognizer.recognize(&pcm).await.map_err(|e| e.to_string())
    }
    .await;
    recognizer.shutdown().await;
    let updates = result?;
    let finals: Vec<_> = updates.iter().filter(|u| u.kind == TranscriptUpdateKind::FinalCandidate).collect();
    let chosen = if finals.is_empty() { updates.iter().collect() } else { finals };
    Ok(chosen
        .into_iter()
        .filter(|u| !u.text.trim().is_empty())
        .map(|u| RecognizedLine { start_ms: u.start.as_millis() as u64, end_ms: u.end.as_millis() as u64, text: u.text.trim().to_string() })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_tool_reports_nothing_and_stop_is_harmless() {
        let mut tool = WavTool::default();
        assert!(tool.finish().is_ok());
        let status = tool.status();
        assert!(!status.capturing && status.path.is_none() && status.error.is_empty());
        let json = serde_json::to_value(&status).unwrap();
        assert!(json.get("elapsedMs").is_some());
    }
}
