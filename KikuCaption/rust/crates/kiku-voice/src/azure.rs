//! Azure AI Speech native speech translation (one step: speech in, translated text and speech
//! out) through the Speech SDK's C API, loaded at run time with libloading.
//!
//! The SDK library (`Microsoft.CognitiveServices.Speech.core.dll`) ships with the publish package
//! under `tools/azure-speech` (see `scripts/fetch-azure-speech.sh`); it is never linked at build
//! time (the app is built with the GNU toolchain, the SDK is an MSVC DLL; the C ABI is shared).
//! A dev build without the DLL reports [`RUNTIME_MISSING`] and Azure speech translation is not
//! offered; there is deliberately no ASR → translation → TTS fallback for Azure.
//!
//! One utterance = one `TranslationRecognizer` fed by a push stream (16 kHz mono PCM, written as
//! it arrives while the key is held) and run in continuous mode, so a long utterance with pauses
//! keeps every phrase. On key release the stream is closed; the service finishes the last phrase,
//! sends its synthesized audio and the session stops.

use crate::engine::{join_text, AudioIn, EngineEvent, EngineOutcome, VoiceEngine};
use crate::wav::{resample_linear, PcmStream};
use crate::{VoiceError, MIC_RATE, OUTPUT_RATE};
use async_trait::async_trait;
use kiku_ai::KeySource;
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// The Speech SDK version `scripts/fetch-azure-speech.sh` bundles (the C API below is declared
/// for it; the C API is stable across 1.x releases).
pub const SPEECH_SDK_VERSION: &str = "1.53.1";

/// File name of the Speech SDK core library on this platform.
pub const LIBRARY_FILE_NAME: &str = if cfg!(windows) {
    "Microsoft.CognitiveServices.Speech.core.dll"
} else if cfg!(target_os = "macos") {
    "libMicrosoft.CognitiveServices.Speech.core.dylib"
} else {
    "libMicrosoft.CognitiveServices.Speech.core.so"
};

/// Shown when the runtime is not next to the program (dev builds, a damaged install).
pub const RUNTIME_MISSING: &str = "需要 Azure 语音组件（tools\\azure-speech）。正式发布包已包含它；开发构建请先运行 scripts/fetch-azure-speech.sh。";

/// Shown when the DLL exists but Windows cannot load it (almost always the missing Visual C++
/// runtime, which the MSVC-built SDK needs).
pub const RUNTIME_LOAD_FAILED: &str = "Azure 语音组件无法加载。它需要 Microsoft Visual C++ 2015–2022 运行库（x64），可从 https://aka.ms/vs/17/release/vc_redist.x64.exe 安装后重启程序。";

/// How long to wait for the service after the key is released before giving up.
const FINISH_TIMEOUT: Duration = Duration::from_secs(20);

/// `<base>/tools/azure-speech`, where the publish package puts the SDK.
pub fn runtime_dir(base: &Path) -> PathBuf {
    base.join("tools").join("azure-speech")
}

/// The SDK library is present in `dir` (not yet loaded).
pub fn runtime_present(dir: &Path) -> bool {
    dir.join(LIBRARY_FILE_NAME).is_file()
}

// ---------------------------------------------------------------- C API

type Handle = *mut c_void;
/// `SPXHR`: `uintptr_t`, 0 on success.
type Hr = usize;
type EventCallback = Option<unsafe extern "C" fn(Handle, Handle, *mut c_void)>;

/// `SPXERR_BUFFER_TOO_SMALL` (`AZAC_ERR_BUFFER_TOO_SMALL`).
const BUFFER_TOO_SMALL: Hr = 0x019;

// PropertyId values (speechapi_cxx_enums.h).
const PROP_PROXY_HOST: c_int = 1100;
const PROP_PROXY_PORT: c_int = 1101;
const PROP_TRANSLATION_VOICE: c_int = 2001;
const PROP_RECO_LANGUAGE: c_int = 3001;
const PROP_LANGUAGE_ID_MODE: c_int = 3205;
const PROP_CANCELLATION_DETAILED_TEXT: c_int = 6002;

// Result_Reason.
const REASON_RECOGNIZED_SPEECH: c_int = 3;
const REASON_TRANSLATING_SPEECH: c_int = 6;
const REASON_TRANSLATED_SPEECH: c_int = 7;
const REASON_SYNTHESIZING_AUDIO: c_int = 8;

// Result_CancellationReason.
const CANCELLATION_END_OF_STREAM: c_int = 2;

macro_rules! api {
    ($($field:ident : fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// Function pointers resolved from the loaded SDK. Valid while the `Library` they came
        /// from is alive (both live in [`AzureSpeechRuntime`]).
        struct Api {
            $($field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            /// # Safety
            /// The declared signatures must match the library's (speechapi_c_*.h of the SDK).
            unsafe fn resolve(lib: &Library) -> Result<Self, String> {
                Ok(Self {
                    $($field: unsafe {
                        *lib.get::<unsafe extern "system" fn($($arg),*) $(-> $ret)?>(concat!(stringify!($field), "\0").as_bytes())
                            .map_err(|e| format!("{}: {e}", stringify!($field)))?
                    },)*
                })
            }
        }
    };
}

api! {
    speech_translation_config_from_endpoint: fn(*mut Handle, *const c_char, *const c_char) -> Hr;
    speech_translation_config_add_target_language: fn(Handle, *const c_char) -> Hr;
    speech_config_get_property_bag: fn(Handle, *mut Handle) -> Hr;
    speech_config_release: fn(Handle) -> Hr;
    property_bag_set_string: fn(Handle, c_int, *const c_char, *const c_char) -> Hr;
    property_bag_get_string: fn(Handle, c_int, *const c_char, *const c_char) -> *const c_char;
    property_bag_free_string: fn(*const c_char) -> Hr;
    property_bag_release: fn(Handle) -> Hr;
    audio_stream_format_create_from_waveformat_pcm: fn(*mut Handle, u32, u8, u8) -> Hr;
    audio_stream_format_release: fn(Handle) -> Hr;
    audio_stream_create_push_audio_input_stream: fn(*mut Handle, Handle) -> Hr;
    push_audio_input_stream_write: fn(Handle, *mut u8, u32) -> Hr;
    push_audio_input_stream_close: fn(Handle) -> Hr;
    audio_stream_release: fn(Handle) -> Hr;
    audio_config_create_audio_input_from_stream: fn(*mut Handle, Handle) -> Hr;
    audio_config_release: fn(Handle) -> Hr;
    create_auto_detect_source_lang_config_from_languages: fn(*mut Handle, *const c_char) -> Hr;
    auto_detect_source_lang_config_release: fn(Handle) -> Hr;
    recognizer_create_translation_recognizer_from_config: fn(*mut Handle, Handle, Handle) -> Hr;
    recognizer_create_translation_recognizer_from_auto_detect_source_lang_config: fn(*mut Handle, Handle, Handle, Handle) -> Hr;
    recognizer_recognizing_set_callback: fn(Handle, EventCallback, *mut c_void) -> Hr;
    recognizer_recognized_set_callback: fn(Handle, EventCallback, *mut c_void) -> Hr;
    recognizer_canceled_set_callback: fn(Handle, EventCallback, *mut c_void) -> Hr;
    recognizer_session_stopped_set_callback: fn(Handle, EventCallback, *mut c_void) -> Hr;
    translator_synthesizing_audio_set_callback: fn(Handle, EventCallback, *mut c_void) -> Hr;
    recognizer_start_continuous_recognition: fn(Handle) -> Hr;
    recognizer_stop_continuous_recognition: fn(Handle) -> Hr;
    recognizer_handle_release: fn(Handle) -> Hr;
    recognizer_event_handle_release: fn(Handle) -> Hr;
    recognizer_recognition_event_get_result: fn(Handle, *mut Handle) -> Hr;
    recognizer_result_handle_release: fn(Handle) -> Hr;
    result_get_reason: fn(Handle, *mut c_int) -> Hr;
    result_get_reason_canceled: fn(Handle, *mut c_int) -> Hr;
    result_get_canceled_error_code: fn(Handle, *mut c_int) -> Hr;
    result_get_text: fn(Handle, *mut c_char, u32) -> Hr;
    result_get_property_bag: fn(Handle, *mut Handle) -> Hr;
    translation_text_result_get_translation_count: fn(Handle, *mut usize) -> Hr;
    translation_text_result_get_translation: fn(Handle, usize, *mut c_char, *mut c_char, *mut usize, *mut usize) -> Hr;
    translation_synthesis_result_get_audio_data: fn(Handle, *mut u8, *mut usize) -> Hr;
}

/// The loaded Speech SDK. Load once and share the `Arc` (each utterance keeps a clone).
pub struct AzureSpeechRuntime {
    api: Api,
    _lib: Library,
    path: PathBuf,
}

impl std::fmt::Debug for AzureSpeechRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureSpeechRuntime").field("path", &self.path).finish_non_exhaustive()
    }
}

impl AzureSpeechRuntime {
    /// Loads [`LIBRARY_FILE_NAME`] from `dir`. The error is a user-facing message
    /// ([`RUNTIME_MISSING`] / [`RUNTIME_LOAD_FAILED`]); the loader's own text goes to the log.
    pub fn load(dir: &Path) -> Result<Arc<Self>, String> {
        let path = dir.join(LIBRARY_FILE_NAME);
        if !path.is_file() {
            return Err(RUNTIME_MISSING.into());
        }
        let lib = open_library(&path).map_err(|e| {
            tracing::warn!(error = %e, "azure speech sdk: load failed");
            RUNTIME_LOAD_FAILED.to_string()
        })?;
        // SAFETY: the declarations above follow the SDK's C headers.
        let api = unsafe { Api::resolve(&lib) }.map_err(|e| {
            tracing::warn!(error = %e, "azure speech sdk: missing symbol");
            format!("Azure 语音组件版本不匹配（{e}）。请使用发布包自带的组件（{SPEECH_SDK_VERSION}）。")
        })?;
        Ok(Arc::new(Self { api, _lib: lib, path }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(windows)]
fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{Library as WinLibrary, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR};
    // SAFETY: loading runs the DLL's initialisers; this is the official SDK build (pinned SHA-256).
    unsafe { WinLibrary::load_with_flags(path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) }.map(Library::from)
}

#[cfg(not(windows))]
fn open_library(path: &Path) -> Result<Library, libloading::Error> {
    // SAFETY: see the Windows variant.
    unsafe { Library::new(path) }
}

// ---------------------------------------------------------------- configuration

#[derive(Clone)]
pub struct AzureTranslateConfig {
    /// `wss://{region}.stt.speech.microsoft.com/speech/universal/v2` or the resource endpoint's
    /// equivalent (see `kiku_ai::azure::azure_url`).
    pub endpoint: String,
    pub keys: Arc<dyn KeySource>,
    /// `auto` or a language code.
    pub source_language: String,
    pub target_language: String,
    /// A neural voice name; empty = [`kiku_ai::azure::default_voice`] for the target.
    pub voice: String,
    /// The provider's proxy (`http://host:port`); empty = the SDK's default (system) behaviour.
    pub proxy: String,
}

impl std::fmt::Debug for AzureTranslateConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AzureTranslateConfig")
            .field("endpoint", &self.endpoint)
            .field("source_language", &self.source_language)
            .field("target_language", &self.target_language)
            .field("voice", &self.voice)
            .finish_non_exhaustive()
    }
}

/// What the recognizer is configured with, derived from [`AzureTranslateConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPlan {
    /// `None` = language identification over [`kiku_ai::azure::AUTO_DETECT_LOCALES`].
    pub source_locale: Option<String>,
    pub target: String,
    pub voice: String,
    /// Proxy host and port.
    pub proxy: Option<(String, u16)>,
}

impl SessionPlan {
    pub fn new(source_language: &str, target_language: &str, voice: &str) -> Result<Self, VoiceError> {
        let source_locale = kiku_ai::azure::azure_locale(source_language);
        if source_locale.is_none() && !kiku_core::is_auto_language(source_language) && !source_language.trim().is_empty() {
            return Err(VoiceError::Unsupported(format!("Azure 语音翻译不支持源语言「{}」。", source_language.trim())));
        }
        if kiku_core::is_auto_language(target_language) || target_language.trim().is_empty() {
            return Err(VoiceError::Config("需要选择翻译目标语言。".into()));
        }
        let target = kiku_ai::azure::translation_target(target_language);
        let voice = match voice.trim() {
            "" => kiku_ai::azure::default_voice(target_language).to_string(),
            v => v.to_string(),
        };
        Ok(Self { source_locale, target, voice, proxy: None })
    }

    pub fn with_proxy(mut self, proxy: &str) -> Self {
        self.proxy = proxy_parts(proxy);
        self
    }

    /// The comma-separated candidate list for language identification.
    pub fn auto_detect_languages() -> String {
        kiku_ai::azure::AUTO_DETECT_LOCALES.join(",")
    }
}

/// Host and port of an `http://host:port` proxy (the SDK takes them as two properties).
pub fn proxy_parts(proxy: &str) -> Option<(String, u16)> {
    let proxy = proxy.trim();
    if proxy.is_empty() {
        return None;
    }
    let with_scheme = if proxy.contains("://") { proxy.to_string() } else { format!("http://{proxy}") };
    authority_parts(&with_scheme)
}

fn authority_parts(s: &str) -> Option<(String, u16)> {
    let rest = s.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || h.starts_with('[') => (h, p.parse::<u16>().ok()?),
        _ => (authority, 80),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.is_empty()).then(|| (host.to_string(), port))
}

/// Maps a cancellation (`Result_CancellationErrorCode`) to the app's error.
pub fn cancellation_error(code: c_int, detail: &str) -> VoiceError {
    let detail: String = detail.trim().chars().take(200).collect();
    match code {
        1 => VoiceError::Auth(401),
        2 => VoiceError::Config(if detail.is_empty() {
            "Azure 拒绝了这个请求（参数无效）。".into()
        } else {
            format!("Azure 拒绝了这个请求：{detail}")
        }),
        3 => VoiceError::RateLimited,
        4 => VoiceError::Auth(403),
        5 => VoiceError::Network("无法连接 Azure 语音服务（请检查区域、终结点与网络）。".into()),
        6 => VoiceError::Timeout,
        8 => VoiceError::Unavailable("Azure 语音服务".into()),
        9 => VoiceError::Unavailable("Azure Speech SDK 运行错误".into()),
        _ => VoiceError::Server { code: format!("azure_{code}") },
    }
}

/// Synthesized audio of one phrase (a WAV file, or bare 16 kHz PCM) → mono at `OUTPUT_RATE`.
pub fn synthesized_audio(bytes: &[u8]) -> Vec<i16> {
    let mut pcm = PcmStream::new(16_000);
    let samples = pcm.push(bytes);
    resample_linear(&samples, pcm.sample_rate, OUTPUT_RATE)
}

// ---------------------------------------------------------------- native session

/// What the SDK callbacks report (on SDK threads).
#[derive(Debug, Clone, PartialEq)]
enum Native {
    /// Partial (`is_final = false`) or final phrase: source text and its translation.
    Phrase { source: String, translated: String, is_final: bool },
    Audio(Vec<u8>),
    Canceled { end_of_stream: bool, code: c_int, detail: String },
    Stopped,
}

/// Passed to the callbacks as their context; freed only after the recognizer is released.
struct CallbackContext {
    runtime: Arc<AzureSpeechRuntime>,
    target: String,
    events: mpsc::UnboundedSender<Native>,
    done: (Mutex<bool>, Condvar),
}

impl CallbackContext {
    fn finish(&self) {
        let (lock, cv) = &self.done;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let (lock, cv) = &self.done;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = cv.wait_timeout_while(guard, timeout, |done| !*done);
    }
}

fn check(hr: Hr, what: &str) -> Result<(), VoiceError> {
    if hr == 0 {
        Ok(())
    } else {
        tracing::warn!(hr = format_args!("{hr:#x}"), what, "azure speech sdk call failed");
        Err(VoiceError::Unavailable(format!("Azure Speech SDK（{what}，{hr:#x}）")))
    }
}

fn cstring(s: &str) -> Result<CString, VoiceError> {
    CString::new(s).map_err(|_| VoiceError::Config("配置里含有无效字符。".into()))
}

/// Releases native handles in reverse creation order (drop runs even on early returns).
struct Handles {
    runtime: Arc<AzureSpeechRuntime>,
    config: Handle,
    format: Handle,
    stream: Handle,
    audio: Handle,
    auto_detect: Handle,
    recognizer: Handle,
    context: *mut CallbackContext,
}

impl Handles {
    fn new(runtime: Arc<AzureSpeechRuntime>) -> Self {
        let null = std::ptr::null_mut();
        Self { runtime, config: null, format: null, stream: null, audio: null, auto_detect: null, recognizer: null, context: std::ptr::null_mut() }
    }
}

impl Drop for Handles {
    fn drop(&mut self) {
        let api = &self.runtime.api;
        // SAFETY: each handle was created by this SDK and is released once; callbacks are
        // detached before the recognizer goes, and the context is freed after it.
        unsafe {
            if !self.recognizer.is_null() {
                let null = std::ptr::null_mut();
                (api.recognizer_recognizing_set_callback)(self.recognizer, None, null);
                (api.recognizer_recognized_set_callback)(self.recognizer, None, null);
                (api.recognizer_canceled_set_callback)(self.recognizer, None, null);
                (api.recognizer_session_stopped_set_callback)(self.recognizer, None, null);
                (api.translator_synthesizing_audio_set_callback)(self.recognizer, None, null);
                (api.recognizer_handle_release)(self.recognizer);
            }
            if !self.auto_detect.is_null() {
                (api.auto_detect_source_lang_config_release)(self.auto_detect);
            }
            if !self.audio.is_null() {
                (api.audio_config_release)(self.audio);
            }
            if !self.stream.is_null() {
                (api.audio_stream_release)(self.stream);
            }
            if !self.format.is_null() {
                (api.audio_stream_format_release)(self.format);
            }
            if !self.config.is_null() {
                (api.speech_config_release)(self.config);
            }
            if !self.context.is_null() {
                drop(Box::from_raw(self.context));
            }
        }
    }
}

/// Microphone input for the worker thread.
enum Feed {
    Pcm(Vec<i16>),
    End,
}

/// Runs one utterance on the calling (blocking) thread: creates the recognizer, streams `feed`
/// into it and waits for the session to stop. Events go to `events`.
fn run_native(
    runtime: Arc<AzureSpeechRuntime>,
    endpoint: &str,
    key: &str,
    plan: &SessionPlan,
    feed: std::sync::mpsc::Receiver<Feed>,
    events: mpsc::UnboundedSender<Native>,
) -> Result<(), VoiceError> {
    let api = &runtime.api;
    let mut h = Handles::new(runtime.clone());
    let endpoint = cstring(endpoint)?;
    let key = cstring(key)?;
    let target = cstring(&plan.target)?;
    let voice = cstring(&plan.voice)?;
    // SAFETY: calls follow the SDK's C API contracts; every out-handle is owned by `h`.
    unsafe {
        check((api.speech_translation_config_from_endpoint)(&mut h.config, endpoint.as_ptr(), key.as_ptr()), "config")?;
        check((api.speech_translation_config_add_target_language)(h.config, target.as_ptr()), "target")?;
        let mut bag: Handle = std::ptr::null_mut();
        check((api.speech_config_get_property_bag)(h.config, &mut bag), "properties")?;
        let set = |id: c_int, value: &CStr| (api.property_bag_set_string)(bag, id, std::ptr::null(), value.as_ptr());
        let mut hr = set(PROP_TRANSLATION_VOICE, &voice);
        if hr == 0 {
            hr = match &plan.source_locale {
                Some(locale) => set(PROP_RECO_LANGUAGE, &cstring(locale)?),
                None => set(PROP_LANGUAGE_ID_MODE, c"Continuous"),
            };
        }
        if hr == 0
            && let Some((host, port)) = &plan.proxy
        {
            hr = set(PROP_PROXY_HOST, &cstring(host)?);
            if hr == 0 {
                hr = set(PROP_PROXY_PORT, &cstring(&port.to_string())?);
            }
        }
        (api.property_bag_release)(bag);
        check(hr, "properties")?;

        check((api.audio_stream_format_create_from_waveformat_pcm)(&mut h.format, MIC_RATE, 16, 1), "format")?;
        check((api.audio_stream_create_push_audio_input_stream)(&mut h.stream, h.format), "stream")?;
        check((api.audio_config_create_audio_input_from_stream)(&mut h.audio, h.stream), "audio")?;
        if plan.source_locale.is_some() {
            check((api.recognizer_create_translation_recognizer_from_config)(&mut h.recognizer, h.config, h.audio), "recognizer")?;
        } else {
            let languages = cstring(&SessionPlan::auto_detect_languages())?;
            check((api.create_auto_detect_source_lang_config_from_languages)(&mut h.auto_detect, languages.as_ptr()), "language id")?;
            check(
                (api.recognizer_create_translation_recognizer_from_auto_detect_source_lang_config)(&mut h.recognizer, h.config, h.auto_detect, h.audio),
                "recognizer",
            )?;
        }

        h.context = Box::into_raw(Box::new(CallbackContext {
            runtime: runtime.clone(),
            target: plan.target.clone(),
            events,
            done: (Mutex::new(false), Condvar::new()),
        }));
        let ctx = h.context as *mut c_void;
        check((api.recognizer_recognizing_set_callback)(h.recognizer, Some(on_recognizing), ctx), "callback")?;
        check((api.recognizer_recognized_set_callback)(h.recognizer, Some(on_recognized), ctx), "callback")?;
        check((api.recognizer_canceled_set_callback)(h.recognizer, Some(on_canceled), ctx), "callback")?;
        check((api.recognizer_session_stopped_set_callback)(h.recognizer, Some(on_session_stopped), ctx), "callback")?;
        check((api.translator_synthesizing_audio_set_callback)(h.recognizer, Some(on_synthesizing), ctx), "callback")?;

        check((api.recognizer_start_continuous_recognition)(h.recognizer), "start")?;

        let mut ended = false;
        while let Ok(item) = feed.recv() {
            match item {
                Feed::Pcm(pcm) => {
                    let mut bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
                    if !bytes.is_empty() {
                        (api.push_audio_input_stream_write)(h.stream, bytes.as_mut_ptr(), bytes.len() as u32);
                    }
                }
                Feed::End => {
                    ended = true;
                    break;
                }
            }
        }
        (api.push_audio_input_stream_close)(h.stream);
        if ended {
            // The service finishes the last phrase and its audio, then stops the session.
            (*h.context).wait(FINISH_TIMEOUT);
        }
        (api.recognizer_stop_continuous_recognition)(h.recognizer);
    }
    Ok(())
}

/// # Safety
/// `ctx` is the [`CallbackContext`] registered with the recognizer.
unsafe fn context<'a>(ctx: *mut c_void) -> Option<&'a CallbackContext> {
    unsafe { (ctx as *const CallbackContext).as_ref() }
}

/// The result of a recognition event. The guard releases the result, then the event.
struct ResultHandle<'a> {
    api: &'a Api,
    handle: Handle,
    event: Handle,
}

impl Drop for ResultHandle<'_> {
    fn drop(&mut self) {
        // SAFETY: obtained from recognizer_recognition_event_get_result / the callback.
        unsafe {
            (self.api.recognizer_result_handle_release)(self.handle);
            (self.api.recognizer_event_handle_release)(self.event);
        }
    }
}

impl<'a> ResultHandle<'a> {
    /// # Safety
    /// `event` is a live event handle passed to a callback.
    unsafe fn from_event(api: &'a Api, event: Handle) -> Option<Self> {
        let mut handle: Handle = std::ptr::null_mut();
        let hr = unsafe { (api.recognizer_recognition_event_get_result)(event, &mut handle) };
        if hr != 0 || handle.is_null() {
            unsafe { (api.recognizer_event_handle_release)(event) };
            return None;
        }
        Some(Self { api, handle, event })
    }

    fn reason(&self) -> c_int {
        let mut r: c_int = -1;
        // SAFETY: live result handle.
        unsafe { (self.api.result_get_reason)(self.handle, &mut r) };
        r
    }

    fn text(&self) -> String {
        let mut buf = vec![0u8; 32 * 1024];
        // SAFETY: the buffer holds `len` bytes; the SDK writes a NUL-terminated string.
        let hr = unsafe { (self.api.result_get_text)(self.handle, buf.as_mut_ptr() as *mut c_char, buf.len() as u32) };
        if hr != 0 {
            return String::new();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }

    /// The translation into `target` (or the only one there is).
    fn translation(&self, target: &str) -> String {
        let api = self.api;
        let mut count = 0usize;
        // SAFETY: live result handle; buffers are sized from the SDK's own size query.
        unsafe {
            if (api.translation_text_result_get_translation_count)(self.handle, &mut count) != 0 {
                return String::new();
            }
            let mut first = None;
            for i in 0..count {
                let (mut lang_size, mut text_size) = (0usize, 0usize);
                let _ = (api.translation_text_result_get_translation)(
                    self.handle,
                    i,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut lang_size,
                    &mut text_size,
                );
                if lang_size == 0 || text_size == 0 {
                    continue;
                }
                let mut lang = vec![0u8; lang_size];
                let mut text = vec![0u8; text_size];
                if (api.translation_text_result_get_translation)(
                    self.handle,
                    i,
                    lang.as_mut_ptr() as *mut c_char,
                    text.as_mut_ptr() as *mut c_char,
                    &mut lang_size,
                    &mut text_size,
                ) != 0
                {
                    continue;
                }
                let lang = c_buf(&lang);
                let text = c_buf(&text);
                if lang.eq_ignore_ascii_case(target) {
                    return text;
                }
                first.get_or_insert(text);
            }
            first.unwrap_or_default()
        }
    }

    fn audio(&self) -> Vec<u8> {
        let api = self.api;
        let mut len = 0usize;
        // SAFETY: live result handle; the buffer is sized from the SDK's size query.
        unsafe {
            let hr = (api.translation_synthesis_result_get_audio_data)(self.handle, std::ptr::null_mut(), &mut len);
            if (hr != 0 && hr != BUFFER_TOO_SMALL) || len == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; len];
            if (api.translation_synthesis_result_get_audio_data)(self.handle, buf.as_mut_ptr(), &mut len) != 0 {
                return Vec::new();
            }
            buf.truncate(len);
            buf
        }
    }

    fn cancellation(&self) -> Native {
        let api = self.api;
        let (mut reason, mut code): (c_int, c_int) = (0, 0);
        let mut detail = String::new();
        // SAFETY: live result handle; the property string is freed with the SDK's own call.
        unsafe {
            (api.result_get_reason_canceled)(self.handle, &mut reason);
            (api.result_get_canceled_error_code)(self.handle, &mut code);
            let mut bag: Handle = std::ptr::null_mut();
            if (api.result_get_property_bag)(self.handle, &mut bag) == 0 && !bag.is_null() {
                let s = (api.property_bag_get_string)(bag, PROP_CANCELLATION_DETAILED_TEXT, std::ptr::null(), c"".as_ptr());
                if !s.is_null() {
                    detail = CStr::from_ptr(s).to_string_lossy().into_owned();
                    (api.property_bag_free_string)(s);
                }
                (api.property_bag_release)(bag);
            }
        }
        Native::Canceled { end_of_stream: reason == CANCELLATION_END_OF_STREAM, code, detail }
    }
}

fn c_buf(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

unsafe extern "C" fn on_recognizing(_reco: Handle, event: Handle, ctx: *mut c_void) {
    let Some(ctx) = (unsafe { context(ctx) }) else { return };
    let Some(result) = (unsafe { ResultHandle::from_event(&ctx.runtime.api, event) }) else { return };
    if result.reason() == REASON_TRANSLATING_SPEECH {
        let _ = ctx.events.send(Native::Phrase { source: result.text(), translated: result.translation(&ctx.target), is_final: false });
    }
}

unsafe extern "C" fn on_recognized(_reco: Handle, event: Handle, ctx: *mut c_void) {
    let Some(ctx) = (unsafe { context(ctx) }) else { return };
    let Some(result) = (unsafe { ResultHandle::from_event(&ctx.runtime.api, event) }) else { return };
    match result.reason() {
        REASON_TRANSLATED_SPEECH => {
            let _ = ctx.events.send(Native::Phrase { source: result.text(), translated: result.translation(&ctx.target), is_final: true });
        }
        REASON_RECOGNIZED_SPEECH => {
            let _ = ctx.events.send(Native::Phrase { source: result.text(), translated: String::new(), is_final: true });
        }
        _ => {}
    }
}

unsafe extern "C" fn on_synthesizing(_reco: Handle, event: Handle, ctx: *mut c_void) {
    let Some(ctx) = (unsafe { context(ctx) }) else { return };
    let Some(result) = (unsafe { ResultHandle::from_event(&ctx.runtime.api, event) }) else { return };
    if result.reason() == REASON_SYNTHESIZING_AUDIO {
        let audio = result.audio();
        if !audio.is_empty() {
            let _ = ctx.events.send(Native::Audio(audio));
        }
    }
}

unsafe extern "C" fn on_canceled(_reco: Handle, event: Handle, ctx: *mut c_void) {
    let Some(ctx) = (unsafe { context(ctx) }) else { return };
    if let Some(result) = unsafe { ResultHandle::from_event(&ctx.runtime.api, event) } {
        let _ = ctx.events.send(result.cancellation());
    }
    ctx.finish();
}

unsafe extern "C" fn on_session_stopped(_reco: Handle, event: Handle, ctx: *mut c_void) {
    let Some(ctx) = (unsafe { context(ctx) }) else { return };
    // SAFETY: the session event handle is ours to release.
    unsafe { (ctx.runtime.api.recognizer_event_handle_release)(event) };
    let _ = ctx.events.send(Native::Stopped);
    ctx.finish();
}

// ---------------------------------------------------------------- engine

/// Collects the phrases of one utterance into the texts shown and returned.
#[derive(Debug, Default)]
struct Transcript {
    source: String,
    translated: String,
}

impl Transcript {
    /// Applies a phrase; returns the (source, translated) texts to show.
    fn apply(&mut self, source: &str, translated: &str, is_final: bool) -> (String, String) {
        let shown = (join_text(&self.source, source), join_text(&self.translated, translated));
        if is_final {
            self.source = shown.0.clone();
            self.translated = shown.1.clone();
        }
        shown
    }
}

pub struct AzureTranslate {
    runtime: Arc<AzureSpeechRuntime>,
    config: AzureTranslateConfig,
}

impl AzureTranslate {
    pub fn new(runtime: Arc<AzureSpeechRuntime>, config: AzureTranslateConfig) -> Self {
        Self { runtime, config }
    }
}

#[async_trait]
impl VoiceEngine for AzureTranslate {
    fn name(&self) -> &'static str {
        "azure"
    }

    async fn run(
        &self,
        mut audio: mpsc::UnboundedReceiver<AudioIn>,
        out: mpsc::UnboundedSender<EngineEvent>,
        target_language: String,
    ) -> Result<EngineOutcome, VoiceError> {
        let target = kiku_core::resolve_voice_target(&target_language, "en");
        let plan = SessionPlan::new(&self.config.source_language, target, &self.config.voice)?.with_proxy(&self.config.proxy);
        let key = self.config.keys.api_key().map_err(VoiceError::Config)?;
        let (feed_tx, feed_rx) = std::sync::mpsc::channel::<Feed>();
        let (native_tx, mut native_rx) = mpsc::unbounded_channel::<Native>();
        let runtime = self.runtime.clone();
        let endpoint = self.config.endpoint.clone();
        let worker_plan = plan.clone();
        let mut worker = tokio::task::spawn_blocking(move || run_native(runtime, &endpoint, &key, &worker_plan, feed_rx, native_tx));

        let mut transcript = Transcript::default();
        let mut had_audio = false;
        let mut failure: Option<VoiceError> = None;
        let mut audio_open = true;
        let mut ended = false;
        let mut worker_done = false;
        let mut native_open = true;
        let finish = tokio::time::sleep(Duration::from_secs(365 * 24 * 3600));
        tokio::pin!(finish);

        loop {
            if worker_done && !native_open {
                break;
            }
            tokio::select! {
                item = audio.recv(), if audio_open => match item {
                    Some(AudioIn::Pcm(p)) => { let _ = feed_tx.send(Feed::Pcm(p)); }
                    Some(AudioIn::End) => {
                        let _ = feed_tx.send(Feed::End);
                        audio_open = false;
                        ended = true;
                        finish.as_mut().reset(tokio::time::Instant::now() + FINISH_TIMEOUT + Duration::from_secs(5));
                    }
                    // Dropping `feed_tx` (on return) makes the worker stop without waiting.
                    None => return Err(VoiceError::Cancelled),
                },
                ev = native_rx.recv(), if native_open => match ev {
                    Some(Native::Phrase { source, translated, is_final }) => {
                        let (s, t) = transcript.apply(&source, &translated, is_final);
                        if !s.is_empty() {
                            let _ = out.send(EngineEvent::SourceText { text: s, is_final });
                        }
                        if !t.is_empty() {
                            let _ = out.send(EngineEvent::TranslatedText { text: t, is_final });
                        }
                    }
                    Some(Native::Audio(bytes)) => {
                        let pcm = synthesized_audio(&bytes);
                        if !pcm.is_empty() {
                            had_audio = true;
                            let _ = out.send(EngineEvent::Audio(pcm));
                        }
                    }
                    Some(Native::Canceled { end_of_stream, code, detail }) => {
                        if !end_of_stream && failure.is_none() {
                            tracing::warn!(code, "azure speech translation canceled");
                            failure = Some(cancellation_error(code, &detail));
                        }
                        if !ended {
                            // The session is over; release the worker instead of waiting for the key.
                            let _ = feed_tx.send(Feed::End);
                        }
                    }
                    Some(Native::Stopped) => {
                        if !ended {
                            let _ = feed_tx.send(Feed::End);
                        }
                    }
                    None => native_open = false,
                },
                res = &mut worker, if !worker_done => {
                    worker_done = true;
                    match res {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => { failure.get_or_insert(e); }
                        Err(_) => { failure.get_or_insert(VoiceError::Unavailable("Azure Speech SDK".into())); }
                    }
                }
                _ = &mut finish => return Err(VoiceError::Timeout),
            }
            if failure.is_some() && !ended {
                // An error while the key is still held: stop now; the rest of the audio is dropped.
                break;
            }
        }
        drop(feed_tx);
        if let Some(e) = failure {
            return Err(e);
        }
        if transcript.source.trim().is_empty() && transcript.translated.trim().is_empty() && !had_audio {
            return Err(VoiceError::NoSpeech);
        }
        Ok(EngineOutcome { source_text: transcript.source, translated_text: transcript.translated, had_audio })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wav::encode_wav;

    #[test]
    fn plan_maps_languages_and_voices() {
        let p = SessionPlan::new("ja", "en", "").unwrap();
        assert_eq!(p, SessionPlan { source_locale: Some("ja-JP".into()), target: "en".into(), voice: "en-US-AvaNeural".into(), proxy: None });
        let p = SessionPlan::new("auto", "zh", " zh-CN-YunxiNeural ").unwrap().with_proxy("http://127.0.0.1:7890");
        assert_eq!(
            p,
            SessionPlan { source_locale: None, target: "zh-Hans".into(), voice: "zh-CN-YunxiNeural".into(), proxy: Some(("127.0.0.1".into(), 7890)) }
        );
        assert_eq!(SessionPlan::new("en", "ja", "").unwrap().voice, "ja-JP-NanamiNeural");
        assert!(matches!(SessionPlan::new("ja", "auto", ""), Err(VoiceError::Config(_))));
        assert!(matches!(SessionPlan::new("xx-unknown", "en", ""), Err(VoiceError::Unsupported(_))));
        let langs = SessionPlan::auto_detect_languages();
        assert!(langs.starts_with("ja-JP,en-US,zh-CN"));
        assert!(langs.split(',').count() <= 10);
    }

    #[test]
    fn proxies_split_into_host_and_port() {
        assert_eq!(proxy_parts(""), None);
        assert_eq!(proxy_parts("http://proxy.local:8080/"), Some(("proxy.local".into(), 8080)));
        assert_eq!(proxy_parts("proxy.local:3128"), Some(("proxy.local".into(), 3128)));
        assert_eq!(proxy_parts("http://user:pw@proxy.local:3128"), Some(("proxy.local".into(), 3128)));
        assert_eq!(proxy_parts("http://proxy.local"), Some(("proxy.local".into(), 80)));
        assert_eq!(proxy_parts("http://[::1]:8888"), Some(("::1".into(), 8888)));
        assert_eq!(proxy_parts("http://proxy:notaport"), None);
    }

    #[test]
    fn cancellations_map_to_app_errors() {
        assert_eq!(cancellation_error(1, "WebSocket upgrade failed: Authentication error (401)"), VoiceError::Auth(401));
        assert_eq!(cancellation_error(4, ""), VoiceError::Auth(403));
        assert_eq!(cancellation_error(3, ""), VoiceError::RateLimited);
        assert_eq!(cancellation_error(6, ""), VoiceError::Timeout);
        assert!(matches!(cancellation_error(5, ""), VoiceError::Network(_)));
        assert!(matches!(cancellation_error(8, ""), VoiceError::Unavailable(_)));
        match cancellation_error(2, &"x".repeat(500)) {
            VoiceError::Config(m) => assert!(m.chars().count() < 230),
            e => panic!("{e:?}"),
        }
        assert_eq!(cancellation_error(7, ""), VoiceError::Server { code: "azure_7".into() });
    }

    #[test]
    fn synthesized_audio_is_resampled_from_wav_or_raw_pcm() {
        let tone: Vec<i16> = (0..1600).map(|i| ((i % 50) as i16 - 25) * 100).collect();
        let from_wav = synthesized_audio(&encode_wav(&tone, 16_000));
        assert!((2398..=2400).contains(&from_wav.len()), "{}", from_wav.len());
        let raw: Vec<u8> = tone.iter().flat_map(|s| s.to_le_bytes()).collect();
        assert_eq!(synthesized_audio(&raw), from_wav);
        let from_24k = synthesized_audio(&encode_wav(&tone, 24_000));
        assert_eq!(from_24k, tone);
    }

    #[test]
    fn transcript_joins_final_phrases_and_shows_partials() {
        let mut t = Transcript::default();
        assert_eq!(t.apply("こんにちは", "Hello", false), ("こんにちは".into(), "Hello".into()));
        assert_eq!(t.apply("こんにちは。", "Hello.", true), ("こんにちは。".into(), "Hello.".into()));
        assert_eq!(t.apply("元気", "How", false), ("こんにちは。元気".into(), "Hello. How".into()));
        t.apply("元気ですか。", "How are you?", true);
        assert_eq!((t.source.as_str(), t.translated.as_str()), ("こんにちは。元気ですか。", "Hello. How are you?"));
    }

    #[test]
    fn a_missing_runtime_is_reported_clearly() {
        let dir = std::env::temp_dir().join(format!("kiku-azure-missing-{}", std::process::id()));
        let err = AzureSpeechRuntime::load(&dir).unwrap_err();
        assert_eq!(err, RUNTIME_MISSING);
        assert!(!runtime_present(&dir));
        assert_eq!(runtime_dir(Path::new("base")), Path::new("base").join("tools").join("azure-speech"));
    }

    #[test]
    fn a_library_that_is_not_the_sdk_is_refused() {
        let dir = std::env::temp_dir().join(format!("kiku-azure-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LIBRARY_FILE_NAME), b"not a library").unwrap();
        let err = AzureSpeechRuntime::load(&dir).unwrap_err();
        assert_eq!(err, RUNTIME_LOAD_FAILED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Loads the bundled SDK when `tools/azure-speech` is present (resolves every symbol; no
    /// network call).
    #[test]
    fn the_bundled_sdk_resolves_every_symbol_when_present() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let dir = runtime_dir(&repo);
        if !runtime_present(&dir) {
            eprintln!("tools/azure-speech not present; skipped");
            return;
        }
        match AzureSpeechRuntime::load(&dir) {
            Ok(rt) => {
                eprintln!("loaded {}", rt.path().display());
                assert!(rt.path().ends_with(LIBRARY_FILE_NAME));
            }
            // A machine without the VC++ runtime cannot load it; that is the documented message.
            Err(e) => assert_eq!(e, RUNTIME_LOAD_FAILED),
        }
    }
}
