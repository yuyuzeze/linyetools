//! AVAssetWriter: an MP4 with one H.264 video track (VideoToolbox, fed ScreenCaptureKit frames)
//! and an optional AAC track (fed 16 kHz mono s16 PCM from the audio timeline).

use super::ns_error_text;
use crate::capture_plan::{self, Ticks};
use crate::RecordingError;
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, Message};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterStatus, AVFileTypeMPEG4, AVMediaTypeAudio, AVMediaTypeVideo,
    AVVideoAllowFrameReorderingKey, AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264, AVVideoCompressionPropertiesKey,
    AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey, AVVideoMaxKeyFrameIntervalKey, AVVideoWidthKey,
};
use objc2_avf_audio::{AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{
    kAudioFormatFlagIsPacked, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
    AudioStreamBasicDescription,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    kCMBlockBufferAssureMemoryNowFlag, CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateWithPacketDescriptions,
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::sync::mpsc;
use std::time::Duration;

const AUDIO_RATE: u32 = crate::timeline::SAMPLE_RATE as u32;

pub(crate) fn cm_time(t: Ticks) -> CMTime {
    CMTime { value: t.value, timescale: t.timescale, flags: CMTimeFlags::Valid, epoch: 0 }
}

pub(crate) fn ticks(t: CMTime) -> Option<Ticks> {
    let (value, timescale, flags) = (t.value, t.timescale, t.flags);
    (flags.contains(CMTimeFlags::Valid) && timescale > 0).then_some(Ticks { value, timescale })
}

fn key(k: Option<&'static NSString>, fallback: &'static str) -> Retained<NSString> {
    k.map(|k| k.retain()).unwrap_or_else(|| NSString::from_str(fallback))
}

fn any<T: Message>(object: Retained<T>) -> Retained<AnyObject> {
    // SAFETY: every Objective-C object is an AnyObject.
    unsafe { Retained::cast_unchecked(object) }
}

fn dict(pairs: &[(Retained<NSString>, Retained<AnyObject>)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|(k, _)| &**k).collect();
    let values: Vec<&AnyObject> = pairs.iter().map(|(_, v)| &**v).collect();
    NSDictionary::from_slices(&keys, &values)
}

fn num_i64(v: i64) -> Retained<AnyObject> {
    any(NSNumber::new_i64(v))
}

fn num_f64(v: f64) -> Retained<AnyObject> {
    any(NSNumber::new_f64(v))
}

pub(crate) struct Writer {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    audio: Option<(Retained<AVAssetWriterInput>, CFRetained<CMFormatDescription>)>,
}

impl Writer {
    pub(crate) fn create(path: &Path, width: u32, height: u32, fps: u32, with_audio: bool) -> Result<Self, RecordingError> {
        let fail = |what: &str| RecordingError::new("writer_failed", format!("无法创建 MP4 写入器：{what}"));
        // AVAssetWriter refuses an existing file; FFmpeg on Windows overwrites (-y) too.
        if path.exists() {
            std::fs::remove_file(path).map_err(|e| fail(&format!("无法覆盖已有文件：{e}")))?;
        }
        let absolute = std::path::absolute(path).map_err(|e| fail(&e.to_string()))?;
        let url = NSURL::from_file_path(&absolute).ok_or_else(|| fail("输出路径无效"))?;
        // SAFETY: plain Objective-C calls with valid arguments; the file type is declared by AVFoundation.
        unsafe {
            let file_type = key(AVFileTypeMPEG4, "public.mpeg-4");
            let writer = AVAssetWriter::initWithURL_fileType_error(AVAssetWriter::alloc(), &url, &file_type)
                .map_err(|e| fail(&ns_error_text(&e)))?;

            let compression = dict(&[
                (key(AVVideoAverageBitRateKey, "AverageBitRate"), num_i64(capture_plan::video_bitrate(width, height, fps) as i64)),
                (key(AVVideoMaxKeyFrameIntervalKey, "MaxKeyFrameInterval"), num_i64(fps as i64 * 2)),
                (key(AVVideoExpectedSourceFrameRateKey, "ExpectedFrameRate"), num_i64(fps as i64)),
                // No B-frames: with reordering the encoder shifts composition times, and on a
                // variable-rate screen stream the shift (≈ one frame gap, often a second or more)
                // lands in the track's media duration and its edit list.
                (key(AVVideoAllowFrameReorderingKey, "AllowFrameReordering"), any(NSNumber::new_bool(false))),
            ]);
            let video_settings = dict(&[
                (key(AVVideoCodecKey, "AVVideoCodecKey"), any(key(AVVideoCodecTypeH264, "avc1"))),
                (key(AVVideoWidthKey, "AVVideoWidthKey"), num_i64(width as i64)),
                (key(AVVideoHeightKey, "AVVideoHeightKey"), num_i64(height as i64)),
                (key(AVVideoCompressionPropertiesKey, "AVVideoCompressionPropertiesKey"), any(compression)),
            ]);
            let video_type = key(AVMediaTypeVideo, "vide");
            if !writer.canApplyOutputSettings_forMediaType(Some(&video_settings), &video_type) {
                return Err(fail(&format!("系统不支持 {width}×{height} 的 H.264 编码设置")));
            }
            let video = AVAssetWriterInput::initWithMediaType_outputSettings(AVAssetWriterInput::alloc(), &video_type, Some(&video_settings));
            video.setExpectsMediaDataInRealTime(true);
            if !writer.canAddInput(&video) {
                return Err(fail("无法添加视频轨"));
            }
            writer.addInput(&video);

            let mut audio = None;
            if with_audio {
                let audio_settings = dict(&[
                    (key(AVFormatIDKey, "AVFormatIDKey"), num_i64(kAudioFormatMPEG4AAC as i64)),
                    (key(AVSampleRateKey, "AVSampleRateKey"), num_f64(AUDIO_RATE as f64)),
                    (key(AVNumberOfChannelsKey, "AVNumberOfChannelsKey"), num_i64(1)),
                ]);
                let audio_type = key(AVMediaTypeAudio, "soun");
                let input = AVAssetWriterInput::initWithMediaType_outputSettings(AVAssetWriterInput::alloc(), &audio_type, Some(&audio_settings));
                input.setExpectsMediaDataInRealTime(true);
                if !writer.canAddInput(&input) {
                    return Err(fail("无法添加音频轨"));
                }
                writer.addInput(&input);
                audio = Some((input, pcm_format().ok_or_else(|| fail("无法创建 PCM 音频格式"))?));
            }

            if !writer.startWriting() {
                let why = writer.error().map(|e| ns_error_text(&e)).unwrap_or_else(|| "startWriting 失败".into());
                return Err(fail(&why));
            }
            Ok(Self { writer, video, audio })
        }
    }

    pub(crate) fn start_session(&self, at: CMTime) {
        // SAFETY: called once, after startWriting, before any append.
        unsafe { self.writer.startSessionAtSourceTime(at) };
    }

    pub(crate) fn failed(&self) -> Option<String> {
        // SAFETY: status / error are plain property reads.
        unsafe {
            (self.writer.status() == AVAssetWriterStatus::Failed)
                .then(|| self.writer.error().map(|e| ns_error_text(&e)).unwrap_or_else(|| "未知错误".into()))
        }
    }

    /// Appends a captured frame; false when the encoder is not ready (frame dropped) or failed.
    pub(crate) fn append_video(&self, frame: &CMSampleBuffer) -> bool {
        // SAFETY: `frame` is a valid sample buffer delivered by ScreenCaptureKit for this session.
        unsafe { self.video.isReadyForMoreMediaData() && self.video.appendSampleBuffer(frame) }
    }

    /// Re-appends `frame` at `at` lasting `duration` (the last picture held until the end).
    pub(crate) fn append_video_copy(&self, frame: &CMSampleBuffer, at: CMTime, duration: CMTime) -> bool {
        let timing = CMSampleTimingInfo {
            duration,
            presentationTimeStamp: at,
            decodeTimeStamp: CMTime { value: 0, timescale: 0, flags: CMTimeFlags::empty(), epoch: 0 },
        };
        let mut out: *mut CMSampleBuffer = ptr::null_mut();
        // SAFETY: one timing entry applied to the single sample; `out` receives a +1 buffer.
        unsafe {
            let status = CMSampleBuffer::create_copy_with_new_timing(None, frame, 1, &timing, NonNull::from(&mut out));
            match NonNull::new(out) {
                Some(copy) if status == 0 => {
                    let copy = CFRetained::from_raw(copy);
                    self.append_video(&copy)
                }
                _ => false,
            }
        }
    }

    /// Appends 16 kHz mono PCM starting at `at` without waiting: `Ok(false)` when the encoder is
    /// not ready for more (the caller keeps the piece and retries), `Err` when the writer failed.
    pub(crate) fn append_pcm(&self, pcm: &[i16], at: CMTime) -> Result<bool, String> {
        let Some((input, format)) = &self.audio else {
            return Ok(true);
        };
        if pcm.is_empty() {
            return Ok(true);
        }
        let bytes = std::mem::size_of_val(pcm);
        // SAFETY: the block buffer owns a copy of `pcm`; the sample buffer describes exactly
        // `pcm.len()` packed s16 mono frames in the format created by `pcm_format`.
        unsafe {
            let mut block: *mut CMBlockBuffer = ptr::null_mut();
            let status = CMBlockBuffer::create_with_memory_block(
                None,
                ptr::null_mut(),
                bytes,
                None,
                ptr::null(),
                0,
                bytes,
                kCMBlockBufferAssureMemoryNowFlag,
                NonNull::from(&mut block),
            );
            let block = match NonNull::new(block) {
                Some(b) if status == 0 => CFRetained::from_raw(b),
                _ => return Err(format!("CMBlockBufferCreateWithMemoryBlock {status}")),
            };
            let status = CMBlockBuffer::replace_data_bytes(NonNull::new_unchecked(pcm.as_ptr() as *mut _), &block, 0, bytes);
            if status != 0 {
                return Err(format!("CMBlockBufferReplaceDataBytes {status}"));
            }
            let mut sample: *mut CMSampleBuffer = ptr::null_mut();
            let status = CMAudioSampleBufferCreateWithPacketDescriptions(
                None,
                Some(&block),
                true,
                None,
                ptr::null_mut(),
                format,
                pcm.len() as _,
                at,
                ptr::null(),
                NonNull::from(&mut sample),
            );
            let sample = match NonNull::new(sample) {
                Some(s) if status == 0 => CFRetained::from_raw(s),
                _ => return Err(format!("CMAudioSampleBufferCreateWithPacketDescriptions {status}")),
            };
            if !input.isReadyForMoreMediaData() {
                return match self.failed() {
                    Some(why) => Err(why),
                    None => Ok(false),
                };
            }
            if input.appendSampleBuffer(&sample) {
                Ok(true)
            } else {
                Err(self.failed().unwrap_or_else(|| "appendSampleBuffer 失败".into()))
            }
        }
    }

    /// Ends the session at `end`, finishes the file and waits for it (up to 30 s).
    pub(crate) fn finish(self, end: Option<CMTime>) -> Result<(), String> {
        // SAFETY: no appends happen after this point (the caller holds the only writer).
        unsafe {
            if let Some(why) = self.failed() {
                return Err(why);
            }
            if self.writer.status() != AVAssetWriterStatus::Writing {
                return Err(format!("写入器状态异常（{}）", self.writer.status().0));
            }
            self.video.markAsFinished();
            if let Some((audio, _)) = &self.audio {
                audio.markAsFinished();
            }
            if let Some(end) = end {
                self.writer.endSessionAtSourceTime(end);
            }
            let (tx, rx) = mpsc::channel::<()>();
            let done = RcBlock::new(move || {
                let _ = tx.send(());
            });
            self.writer.finishWritingWithCompletionHandler(&done);
            if rx.recv_timeout(Duration::from_secs(30)).is_err() {
                self.writer.cancelWriting();
                return Err("等待 MP4 写入完成超时（30 秒）".into());
            }
            match self.writer.status() {
                AVAssetWriterStatus::Completed => Ok(()),
                _ => Err(self.failed().unwrap_or_else(|| format!("写入器状态 {}", self.writer.status().0))),
            }
        }
    }

    /// A failed start: discard the partial file.
    pub(crate) fn cancel(self) {
        // SAFETY: plain call; the writer is not used afterwards.
        unsafe {
            if self.writer.status() == AVAssetWriterStatus::Writing {
                self.writer.cancelWriting();
            }
        }
    }
}

/// 16 kHz, mono, packed native-endian s16: the timeline's PCM.
fn pcm_format() -> Option<CFRetained<CMFormatDescription>> {
    let asbd = AudioStreamBasicDescription {
        mSampleRate: AUDIO_RATE as f64,
        mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked,
        mBytesPerPacket: 2,
        mFramesPerPacket: 1,
        mBytesPerFrame: 2,
        mChannelsPerFrame: 1,
        mBitsPerChannel: 16,
        mReserved: 0,
    };
    let mut out: *const CMFormatDescription = ptr::null();
    // SAFETY: `asbd` outlives the call; no layout, cookie or extensions; `out` gets a +1 object.
    unsafe {
        let status = CMAudioFormatDescriptionCreate(
            None,
            NonNull::from(&asbd),
            0,
            ptr::null(),
            0,
            ptr::null(),
            None,
            NonNull::from(&mut out),
        );
        if status != 0 {
            return None;
        }
        NonNull::new(out as *mut CMFormatDescription).map(|p| CFRetained::from_raw(p))
    }
}
