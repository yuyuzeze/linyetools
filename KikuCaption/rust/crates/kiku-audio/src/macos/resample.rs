//! Mono `f32` at the device rate → 16 kHz mono `i16`, with AudioToolbox's `AudioConverter`
//! (sample-rate conversion and float→int in one step). Runs on our capture thread, never on the
//! real-time IOProc thread.

use super::hal::{status_text, OSStatus};
use crate::{AudioError, SAMPLE_RATE};
use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterNew, AudioConverterRef,
};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM,
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioStreamPacketDescription,
};
use std::ffi::c_void;
use std::ptr::NonNull;

/// Returned by the input proc when it has handed over everything: the converter stops and keeps
/// its filter state (unlike returning 0 packets with noErr, which would mean end of stream).
const NO_MORE_INPUT: OSStatus = 0x6b6b6e64; // 'kknd'

fn mono_f32(rate: f64) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 4,
        mFramesPerPacket: 1,
        mBytesPerFrame: 4,
        mChannelsPerFrame: 1,
        mBitsPerChannel: 32,
        mReserved: 0,
    }
}

pub(crate) fn mono_i16(rate: f64) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: rate,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 2,
        mFramesPerPacket: 1,
        mBytesPerFrame: 2,
        mChannelsPerFrame: 1,
        mBitsPerChannel: 16,
        mReserved: 0,
    }
}

pub(crate) struct Resampler {
    conv: AudioConverterRef,
    rate_in: f64,
    /// Input handed to the converter during one `process` call.
    input: Vec<f32>,
    pos: usize,
}

// SAFETY: the converter is used from one thread at a time (`&mut self`); AudioConverter objects
// are not tied to the thread that created them.
unsafe impl Send for Resampler {}

impl Resampler {
    pub fn new(rate_in: f64) -> Result<Self, AudioError> {
        let src = mono_f32(rate_in);
        let dst = mono_i16(SAMPLE_RATE as f64);
        let mut conv: AudioConverterRef = std::ptr::null_mut();
        // SAFETY: both descriptions are valid locals; `conv` receives the new converter.
        let status = unsafe { AudioConverterNew(NonNull::from(&src), NonNull::from(&dst), NonNull::from(&mut conv)) };
        if status != 0 || conv.is_null() {
            return Err(AudioError::Device(format!("无法创建音频重采样器：{}", status_text(status))));
        }
        Ok(Self { conv, rate_in, input: Vec::with_capacity(16 * 1024), pos: 0 })
    }

    /// Converts `samples` (mono f32 at `rate_in`), replacing the contents of `out`. The converter
    /// keeps its filter history between calls, so chunk boundaries are seamless.
    pub fn process(&mut self, samples: &[f32], out: &mut Vec<i16>) -> Result<(), AudioError> {
        out.clear();
        if samples.is_empty() {
            return Ok(());
        }
        self.input.clear();
        self.input.extend_from_slice(samples);
        self.pos = 0;
        // Room for every output frame this input can produce, plus slack for the filter's delay,
        // so the converter always asks for all of the input (and never keeps a pointer into it).
        let expected = (samples.len() as f64 * SAMPLE_RATE as f64 / self.rate_in).ceil() as usize;
        let mut capacity = expected + 512;
        out.resize(capacity, 0);
        let mut produced_total = 0usize;
        loop {
            if capacity == produced_total {
                // Never stop before the input proc reported NO_MORE_INPUT: the converter may still
                // point into `self.input`, which the next call overwrites.
                capacity += 1024;
                out.resize(capacity, 0);
            }
            let room = capacity - produced_total;
            let mut list = AudioBufferList {
                mNumberBuffers: 1,
                mBuffers: [AudioBuffer {
                    mNumberChannels: 1,
                    mDataByteSize: (room * 2) as u32,
                    mData: out[produced_total..].as_mut_ptr().cast(),
                }],
            };
            let mut packets = room as u32;
            // SAFETY: `list` describes the writable tail of `out`; `self` outlives the call and is
            // the input proc's user data; no packet descriptions for PCM.
            let status = unsafe {
                AudioConverterFillComplexBuffer(
                    self.conv,
                    Some(input_proc),
                    (self as *mut Self).cast(),
                    NonNull::from(&mut packets),
                    NonNull::from(&mut list),
                    std::ptr::null_mut(),
                )
            };
            produced_total += (packets as usize).min(room);
            match status {
                NO_MORE_INPUT => break,
                0 if packets == 0 => break, // defensive: no progress
                // Output full (or the converter returned early): ask again until the input proc
                // has handed over everything.
                0 => continue,
                other => {
                    out.truncate(produced_total);
                    return Err(AudioError::Device(format!("音频重采样失败：{}", status_text(other))));
                }
            }
        }
        out.truncate(produced_total);
        Ok(())
    }
}

impl Drop for Resampler {
    fn drop(&mut self) {
        // SAFETY: `conv` came from AudioConverterNew and is disposed exactly once.
        unsafe { AudioConverterDispose(self.conv) };
    }
}

/// Hands the converter the rest of `Resampler::input`. Never panics (plain arithmetic only).
unsafe extern "C-unwind" fn input_proc(
    _conv: AudioConverterRef,
    io_packets: NonNull<u32>,
    io_data: NonNull<AudioBufferList>,
    _out_desc: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> OSStatus {
    // SAFETY: `user` is the `Resampler` passed to FillComplexBuffer, exclusively borrowed for the
    // duration of that call; `io_packets` / `io_data` are valid for this callback.
    unsafe {
        let this = &mut *user.cast::<Resampler>();
        let wanted = *io_packets.as_ptr() as usize;
        let left = this.input.len() - this.pos;
        let n = wanted.min(left);
        let list = &mut *io_data.as_ptr();
        if n == 0 {
            *io_packets.as_ptr() = 0;
            list.mBuffers[0].mDataByteSize = 0;
            list.mBuffers[0].mData = std::ptr::null_mut();
            return NO_MORE_INPUT;
        }
        list.mNumberBuffers = 1;
        list.mBuffers[0].mNumberChannels = 1;
        list.mBuffers[0].mDataByteSize = (n * 4) as u32;
        list.mBuffers[0].mData = this.input.as_mut_ptr().add(this.pos).cast();
        *io_packets.as_ptr() = n as u32;
        this.pos += n;
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: f64, secs: f64) -> Vec<f32> {
        let n = (rate * secs) as usize;
        (0..n).map(|i| (i as f64 * 440.0 * std::f64::consts::TAU / rate).sin() as f32 * 0.5).collect()
    }

    #[test]
    fn converts_48k_float_to_16k_int_in_chunks() {
        let mut r = Resampler::new(48_000.0).unwrap();
        let input = tone(48_000.0, 1.0);
        let mut all = Vec::new();
        let mut out = Vec::new();
        for chunk in input.chunks(441) {
            r.process(chunk, &mut out).unwrap();
            all.extend_from_slice(&out);
        }
        // One second in → about 16000 samples out (minus the filter's delay).
        assert!((15_500..=16_100).contains(&all.len()), "{}", all.len());
        let peak = all[2000..].iter().map(|s| s.unsigned_abs()).max().unwrap();
        assert!((14_000..=18_500).contains(&peak), "amplitude kept: {peak}");
    }

    #[test]
    fn same_rate_is_a_format_conversion() {
        let mut r = Resampler::new(16_000.0).unwrap();
        let mut out = Vec::new();
        r.process(&[0.0, 0.5, -0.5, 1.0], &mut out).unwrap();
        assert!(out.len() <= 4);
        r.process(&[], &mut out).unwrap();
        assert!(out.is_empty());
    }
}
