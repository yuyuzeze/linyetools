//! Runs against the real audio devices only when KIKU_REAL_AUDIO=1.

use kiku_audio::mixer::{MixOptions, SessionMixer};
use std::time::Duration;

fn enabled() -> bool {
    std::env::var("KIKU_REAL_AUDIO").as_deref() == Ok("1")
}

#[test]
fn system_and_mic_mix_follows_the_clock() {
    if !enabled() {
        return;
    }
    println!("output: {:?}", kiku_audio::devices::default_output());
    println!("inputs: {:?}", kiku_audio::devices::capture_devices());
    let opts = MixOptions { record_system_audio: true, record_microphone: true, microphone_device_id: None };
    let (mixer, mut rx) = SessionMixer::start(&opts, 2, 20).expect("start");
    std::thread::sleep(Duration::from_millis(1500));
    mixer.stop();
    for r in rx.iter_mut() {
        let mut total = 0usize;
        while let Ok(c) = r.try_recv() {
            total += c.expect("no fault").len();
        }
        println!("consumer received {total} samples");
        assert!((23_000..=25_000).contains(&total), "{total}");
    }
}

#[test]
fn level_meter_opens_the_default_microphone() {
    if !enabled() || kiku_audio::devices::capture_devices().is_empty() {
        return; // e.g. a remote-desktop session without an input device
    }
    let m = kiku_audio::meter::LevelMeter::default();
    assert!(m.start(None));
    std::thread::sleep(Duration::from_millis(500));
    println!("mic level {:.4}, available {}", m.level(), m.is_available());
    assert!(m.is_available());
    m.stop();
}
