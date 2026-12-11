//! A live microphone level (0..1 RMS) for the audio settings page.

use crate::capture::{Capture, Source};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct LevelMeter {
    level: Arc<Mutex<f64>>,
    capture: Mutex<Option<Capture>>,
}

impl LevelMeter {
    /// (Re)starts metering on a device; false if it cannot be opened.
    pub fn start(&self, device_id: Option<String>) -> bool {
        self.stop();
        let level = self.level.clone();
        match Capture::start(Source::Microphone(device_id), move |pcm| update(&level, pcm)) {
            Ok(c) => {
                *self.capture.lock().unwrap() = Some(c);
                true
            }
            Err(_) => false,
        }
    }

    pub fn level(&self) -> f64 {
        *self.level.lock().unwrap()
    }

    pub fn is_available(&self) -> bool {
        self.capture.lock().unwrap().as_ref().is_some_and(|c| !c.is_finished())
    }

    pub fn stop(&self) {
        if let Some(c) = self.capture.lock().unwrap().take() {
            let _ = c.stop();
        }
        *self.level.lock().unwrap() = 0.0;
    }
}

fn update(level: &Mutex<f64>, pcm: &[i16]) {
    if pcm.is_empty() {
        return;
    }
    let sum: f64 = pcm.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    let rms = (sum / pcm.len() as f64).sqrt() / i16::MAX as f64;
    let mut l = level.lock().unwrap();
    // Fast attack, slow release.
    *l = if rms > *l { rms } else { *l * 0.8 + rms * 0.2 };
}
