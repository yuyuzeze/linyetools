//! The CTC ONNX model through `ort` (`load-dynamic`).
//!
//! `ort` allows one ONNX Runtime library and one environment per process, so both live in
//! process-wide statics. Open the library sherpa-onnx already uses (same full path): the OS then
//! hands back the module that is already loaded and both share one onnxruntime. Loading a second,
//! different onnxruntime into the process would mix two runtimes and is refused here.

use crate::fbank::{DIM, Fbank};
use crate::CtcError;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static RUNTIME: OnceLock<(PathBuf, ort::environment::Environment)> = OnceLock::new();
static INIT: Mutex<()> = Mutex::new(());

/// Opens onnxruntime from `path` (full path) once per process. Calling it again with the same
/// file is a no-op; another file is an error.
pub fn init_onnxruntime(path: &Path) -> Result<(), CtcError> {
    let fail = |message: String| CtcError::RuntimeLoadFailed { path: path.to_path_buf(), message };
    let _lock = INIT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((loaded, _)) = RUNTIME.get() {
        return if same_file(loaded, path) {
            Ok(())
        } else {
            Err(fail(format!("onnxruntime was already loaded from {}", loaded.display())))
        };
    }
    if !path.is_file() {
        return Err(fail("file not found".into()));
    }
    let env = ort::init_from(path)
        .map_err(|e| fail(e.to_string()))?
        .with_name("kiku-ctc")
        .with_telemetry(false)
        .build()
        .map_err(|e| fail(e.to_string()))?;
    tracing::info!(path = %path.display(), "onnxruntime opened for the hotword CTC path");
    let _ = RUNTIME.set((path.to_path_buf(), env));
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Frame-level log-probabilities of one utterance.
#[derive(Debug, Clone, PartialEq)]
pub struct LogProbs {
    /// Row-major `[frames, vocab]`, already log-softmaxed by the model.
    pub data: Vec<f32>,
    pub vocab: usize,
    /// Frames to decode: `num_frames / subsampling_factor`, capped at the model output (as
    /// sherpa-onnx does; the model often emits one more frame).
    pub frames: usize,
}

/// A loaded NeMo CTC model. `run` takes `&mut` in ort, so the session sits behind a mutex; the
/// app transcribes one segment at a time, so it is never contended in practice.
pub struct CtcModel {
    session: Mutex<Session>,
    fbank: Fbank,
    subsampling: usize,
    path: PathBuf,
}

impl CtcModel {
    /// Loads `model` with `num_threads` intra-op threads. [`init_onnxruntime`] must have succeeded.
    pub fn load(model: &Path, num_threads: usize) -> Result<Self, CtcError> {
        if !model.is_file() {
            return Err(CtcError::ModelNotFound(model.to_path_buf()));
        }
        let fail = |message: String| CtcError::ModelLoadFailed { path: model.to_path_buf(), message };
        let Some((_, env)) = RUNTIME.get() else {
            return Err(fail("onnxruntime is not initialised (call init_onnxruntime first)".into()));
        };
        let session = Session::builder(env)
            .and_then(|b| b.with_optimization_level(GraphOptimizationLevel::Level3).map_err(Into::into))
            .and_then(|b| b.with_intra_threads(num_threads.max(1)).map_err(Into::into))
            .and_then(|b| b.with_inter_threads(1).map_err(Into::into))
            .map_err(|e: ort::Error| fail(e.to_string()))?
            .commit_from_file(model)
            .map_err(|e| fail(e.to_string()))?;
        let subsampling = session
            .metadata()
            .ok()
            .and_then(|m| m.custom("subsampling_factor"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(8);
        let names: Vec<&str> = session.inputs().iter().map(|i| i.name()).collect();
        if !(names.contains(&"audio_signal") && names.contains(&"length")) {
            return Err(fail(format!("unexpected inputs {names:?}; expected a NeMo CTC export")));
        }
        Ok(Self { session: Mutex::new(session), fbank: Fbank::new(), subsampling, path: model.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Features plus forward pass for one 16 kHz buffer. `None` when it is too short for a frame.
    pub fn log_probs(&self, samples: &[f32]) -> Result<Option<LogProbs>, CtcError> {
        let feats = self.fbank.compute(samples);
        let t = feats.len() / DIM;
        if t == 0 {
            return Ok(None);
        }
        // [T, 80] -> [1, 80, T]
        let mut chw = vec![0f32; feats.len()];
        for (i, row) in feats.as_chunks::<DIM>().0.iter().enumerate() {
            for (d, v) in row.iter().enumerate() {
                chw[d * t + i] = *v;
            }
        }
        let fail = |e: ort::Error| CtcError::DecodeFailed(e.to_string());
        let audio = Tensor::from_array(([1usize, DIM, t], chw)).map_err(fail)?;
        let length = Tensor::from_array(([1usize], vec![t as i64])).map_err(fail)?;
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = session.run(ort::inputs!["audio_signal" => audio, "length" => length]).map_err(fail)?;
        let (shape, data) = outputs["logprobs"].try_extract_tensor::<f32>().map_err(fail)?;
        if shape.len() != 3 || shape[0] != 1 {
            return Err(CtcError::DecodeFailed(format!("unexpected output shape {shape:?}")));
        }
        let (out_frames, vocab) = (shape[1] as usize, shape[2] as usize);
        Ok(Some(LogProbs { data: data.to_vec(), vocab, frames: (t / self.subsampling).min(out_frames) }))
    }
}
