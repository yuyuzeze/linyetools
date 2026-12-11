//! Progress for a long download. `phase_key` is a localization key, never a sentence.

use serde::Serialize;

pub const PHASE_DOWNLOADING: &str = "Install.Downloading";
pub const PHASE_VERIFYING: &str = "Install.Verifying";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub phase_key: String,
    pub completed_bytes: u64,
    pub total_bytes: Option<u64>,
}

impl InstallProgress {
    pub fn new(phase_key: impl Into<String>, completed_bytes: u64, total_bytes: Option<u64>) -> Self {
        Self { phase_key: phase_key.into(), completed_bytes, total_bytes }
    }

    /// 0.0–1.0 when a total is known.
    pub fn fraction(&self) -> Option<f64> {
        self.total_bytes.filter(|t| *t > 0).map(|t| (self.completed_bytes as f64 / t as f64).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fraction_is_clamped_and_absent_without_a_total() {
        assert_eq!(InstallProgress::new("x", 50, Some(100)).fraction(), Some(0.5));
        assert_eq!(InstallProgress::new("x", 200, Some(100)).fraction(), Some(1.0));
        assert_eq!(InstallProgress::new("x", 1, None).fraction(), None);
        assert_eq!(InstallProgress::new("x", 1, Some(0)).fraction(), None);
    }
}
