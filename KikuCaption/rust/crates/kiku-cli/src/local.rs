//! The local recognizer: sherpa-onnx greedy, or ort + hotword beam search when `--hotwords` is set.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, SherpaRuntime};
use kiku_speech::OfflineTranscriber;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `--hotwords` / `--hotword-score`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LocalHotwords {
    pub file: Option<PathBuf>,
    pub score: f32,
}

/// Loads the local CTC model. Blocking (seconds).
pub(crate) fn local_transcriber(
    runtime: &Arc<SherpaRuntime>,
    model: &Path,
    tokens: &Path,
    hotwords: &LocalHotwords,
) -> Result<Arc<dyn OfflineTranscriber>, CliError> {
    let Some(file) = &hotwords.file else {
        let recognizer = CtcRecognizer::new(
            runtime,
            &CtcModelConfig { model: model.to_path_buf(), tokens: tokens.to_path_buf(), num_threads: NUM_THREADS },
        )?;
        return Ok(Arc::new(recognizer));
    };
    let lines = read_hotwords(file)?;
    let onnxruntime = runtime
        .onnxruntime_path()
        .ok_or_else(|| CliError::new("运行库目录中没有 onnxruntime，无法使用热词。"))?
        .to_path_buf();
    let mut cfg = HotwordCtcConfig::new(model.to_path_buf(), tokens.to_path_buf(), onnxruntime, NUM_THREADS as usize);
    cfg.hotword_score = hotwords.score;
    let recognizer = HotwordCtcRecognizer::new(&cfg)?;
    let sequences = recognizer.set_hotwords(&lines);
    eprintln!("hotwords {} terms -> {sequences} token sequences (ort prefix beam, score {})", lines.len(), hotwords.score);
    Ok(Arc::new(recognizer))
}

fn read_hotwords(file: &Path) -> Result<Vec<String>, CliError> {
    let text = std::fs::read_to_string(file).map_err(|e| CliError::new(format!("无法读取热词文件 {}：{e}", file.display())))?;
    Ok(text
        .lines()
        .map(|l| l.trim_start_matches('\u{feff}').trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotword_file_skips_comments_blanks_and_bom() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.txt");
        std::fs::write(&p, "\u{feff}施策\n\n# note\n GitHub :2.5 \n").unwrap();
        assert_eq!(read_hotwords(&p).unwrap(), vec!["施策", "GitHub :2.5"]);
        assert!(read_hotwords(&dir.path().join("none.txt")).is_err());
    }
}
