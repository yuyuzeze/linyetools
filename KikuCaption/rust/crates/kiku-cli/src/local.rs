//! The local recognizer: sherpa-onnx greedy, or ort + hotword beam search when `--hotwords` is set.
//! Lines of the hotword file are `hotword`, `hotword<TAB>replacement` or `hotword = replacement`;
//! the hotword may end in ` :score`. Results show the replacement where one is given.

use crate::config::NUM_THREADS;
use crate::error::CliError;
use kiku_core::hotwords::{bare, parse_entry_line, Replacement};
use kiku_core::replace::Replacer;
use kiku_ctc::{HotwordCtcConfig, HotwordCtcRecognizer};
use kiku_sherpa::{CtcModelConfig, CtcRecognizer, SherpaRuntime};
use kiku_speech::{OfflineTranscriber, ReplacingTranscriber};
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
    let (lines, replacements) = read_hotwords(file)?;
    let onnxruntime = runtime
        .onnxruntime_path()
        .ok_or_else(|| CliError::new("运行库目录中没有 onnxruntime，无法使用热词。"))?
        .to_path_buf();
    let mut cfg = HotwordCtcConfig::new(model.to_path_buf(), tokens.to_path_buf(), onnxruntime, NUM_THREADS as usize);
    cfg.hotword_score = hotwords.score;
    let recognizer = HotwordCtcRecognizer::new(&cfg)?;
    let sequences = recognizer.set_hotwords(&lines);
    eprintln!(
        "hotwords {} terms -> {sequences} token sequences (ort prefix beam, score {}), {} replacements",
        lines.len(),
        hotwords.score,
        replacements.len()
    );
    let replacer = Replacer::new(&lines, &replacements).map(Arc::new);
    Ok(ReplacingTranscriber::wrap(Arc::new(recognizer), replacer))
}

/// The hotwords (with any score suffix) and the replacements of a hotword file.
fn read_hotwords(file: &Path) -> Result<(Vec<String>, Vec<Replacement>), CliError> {
    let text = std::fs::read_to_string(file).map_err(|e| CliError::new(format!("无法读取热词文件 {}：{e}", file.display())))?;
    let mut hotwords = Vec::new();
    let mut replacements = Vec::new();
    for (hotword, replacement) in text.lines().filter_map(parse_entry_line) {
        if let Some(replacement) = replacement {
            replacements.push(Replacement { hotword: bare(&hotword).to_string(), replacement });
        }
        hotwords.push(hotword);
    }
    Ok((hotwords, replacements))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotword_file_skips_comments_blanks_and_bom_and_reads_replacements() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("h.txt");
        std::fs::write(&p, "\u{feff}施策\n\n# note\n GitHub :2.5 \nジェミニ :2\tGemini\nクロード = Claude\n").unwrap();
        let (hot, reps) = read_hotwords(&p).unwrap();
        assert_eq!(hot, vec!["施策", "GitHub :2.5", "ジェミニ :2", "クロード"]);
        let rep = |h: &str, r: &str| Replacement { hotword: h.into(), replacement: r.into() };
        assert_eq!(reps, vec![rep("ジェミニ", "Gemini"), rep("クロード", "Claude")]);
        assert!(read_hotwords(&dir.path().join("none.txt")).is_err());
    }
}
