//! The meeting lifecycle. The state machine is pure: it holds no audio, worker or database.
//! Capabilities are snapshotted once at start so a settings change cannot alter a running meeting.

use crate::SessionState;
use serde::Serialize;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum PreflightSeverity {
    Pass,
    Warn,
    Block,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightCheck {
    pub name: String,
    pub severity: PreflightSeverity,
    pub detail: String,
}

/// Facts gathered before a meeting. The evaluator does not touch the disk or the network.
#[derive(Debug, Clone)]
pub struct PreflightInputs {
    pub speech_recognition_requested: bool,
    pub dotnet_ok: bool,
    pub speech_worker_ok: bool,
    pub model_ok: bool,
    pub sqlite_ok: bool,
    pub wasapi_device_ok: bool,
    pub output_writable: bool,
    pub disk_ok: bool,
    pub free_disk_gb: f64,
    pub required_disk_gb: f64,
    pub ffmpeg_ok: bool,
    pub ffprobe_ok: bool,
    pub encoder_ok: bool,
    pub capture_target_ok: bool,
    pub translation_enabled: bool,
    pub translation_config_ok: bool,
    pub dpapi_key_readable: bool,
}

impl Default for PreflightInputs {
    fn default() -> Self {
        Self {
            speech_recognition_requested: true,
            dotnet_ok: true,
            speech_worker_ok: false,
            model_ok: false,
            sqlite_ok: false,
            wasapi_device_ok: false,
            output_writable: false,
            disk_ok: false,
            free_disk_gb: 0.0,
            required_disk_gb: 0.0,
            ffmpeg_ok: false,
            ffprobe_ok: false,
            encoder_ok: false,
            capture_target_ok: false,
            translation_enabled: false,
            translation_config_ok: false,
            dpapi_key_readable: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub checks: Vec<PreflightCheck>,
    pub recording_available: bool,
    pub translation_available: bool,
}

impl PreflightReport {
    pub fn has_blocking(&self) -> bool {
        self.checks.iter().any(|c| c.severity == PreflightSeverity::Block)
    }

    pub fn has_warnings(&self) -> bool {
        self.checks.iter().any(|c| c.severity == PreflightSeverity::Warn)
    }
}

pub fn evaluate_preflight(inputs: &PreflightInputs) -> PreflightReport {
    let mut checks = vec![
        required(".NET 运行环境", inputs.dotnet_ok, "缺少 .NET 运行环境"),
        required_or_skip("语音识别程序", inputs.speech_worker_ok, "缺少 kiku-worker（请重新安装）", inputs.speech_recognition_requested),
        required_or_skip("Whisper small 模型", inputs.model_ok, "模型未下载（环境页可一键下载）", inputs.speech_recognition_requested),
        required("SQLite 可打开", inputs.sqlite_ok, "数据库无法打开"),
        required("系统音频输出设备", inputs.wasapi_device_ok, "未检测到 WASAPI 输出设备"),
        required("输出目录可写", inputs.output_writable, "输出目录不可写（请选择用户可写目录）"),
        required(
            "磁盘空间充足",
            inputs.disk_ok,
            &format!("可用 {:.1} GB < 需 {:.1} GB", inputs.free_disk_gb, inputs.required_disk_gb),
        ),
    ];
    let recording_available = inputs.ffmpeg_ok && inputs.ffprobe_ok && inputs.encoder_ok && inputs.capture_target_ok;
    checks.push(warnable("FFmpeg / ffprobe", inputs.ffmpeg_ok && inputs.ffprobe_ok, "未找到 FFmpeg/ffprobe（可仅字幕，不录屏）"));
    checks.push(warnable("视频编码器探测", inputs.encoder_ok, "编码器不可用（可仅字幕）"));
    checks.push(warnable("捕获目标有效", inputs.capture_target_ok, "所选捕获目标无效（请重新选择）"));

    let mut translation_available = false;
    if inputs.translation_enabled {
        let ok = inputs.translation_config_ok && inputs.dpapi_key_readable;
        translation_available = ok;
        checks.push(warnable("翻译配置 + 密钥", ok, "翻译配置或密钥不可用（将只保存原文）"));
    }

    PreflightReport { checks, recording_available, translation_available }
}

fn required(name: &str, ok: bool, fail: &str) -> PreflightCheck {
    PreflightCheck { name: name.into(), severity: if ok { PreflightSeverity::Pass } else { PreflightSeverity::Block }, detail: if ok { "通过" } else { fail }.into() }
}

fn required_or_skip(name: &str, ok: bool, fail: &str, needed: bool) -> PreflightCheck {
    if needed {
        required(name, ok, fail)
    } else {
        PreflightCheck { name: name.into(), severity: PreflightSeverity::Skip, detail: "当前录制模式不需要".into() }
    }
}

fn warnable(name: &str, ok: bool, fail: &str) -> PreflightCheck {
    PreflightCheck { name: name.into(), severity: if ok { PreflightSeverity::Pass } else { PreflightSeverity::Warn }, detail: if ok { "通过" } else { fail }.into() }
}

/// What one meeting will do. Translation and correction both require recognition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCapabilities {
    pub recording_enabled: bool,
    pub speech_recognition_enabled: bool,
    pub translation_enabled: bool,
    pub post_meeting_correction_enabled: bool,
}

impl SessionCapabilities {
    pub fn compute(
        recording_available: bool,
        speech_recognition_enabled: bool,
        translation_effective: bool,
        post_meeting_correction_requested: bool,
    ) -> Self {
        Self {
            recording_enabled: recording_available,
            speech_recognition_enabled,
            translation_enabled: speech_recognition_enabled && translation_effective,
            post_meeting_correction_enabled: speech_recognition_enabled && post_meeting_correction_requested,
        }
    }

    pub fn is_recording_only(self) -> bool {
        self.recording_enabled && !self.speech_recognition_enabled
    }

    pub fn produces_nothing(self) -> bool {
        !self.recording_enabled && !self.speech_recognition_enabled
    }
}

type Listener = Box<dyn Fn(SessionState, SessionState) + Send>;

/// Legal transitions only. Duplicate starts fail; stop is idempotent.
pub struct SessionStateMachine {
    state: Mutex<SessionState>,
    listeners: Mutex<Vec<Listener>>,
}

impl Default for SessionStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStateMachine {
    pub fn new() -> Self {
        Self { state: Mutex::new(SessionState::Idle), listeners: Mutex::new(Vec::new()) }
    }

    pub fn state(&self) -> SessionState {
        *self.lock()
    }

    pub fn can_start(&self) -> bool {
        matches!(self.state(), SessionState::Idle | SessionState::Completed | SessionState::Faulted)
    }

    pub fn can_stop(&self) -> bool {
        matches!(self.state(), SessionState::Preflight | SessionState::Starting | SessionState::Running)
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.state(), SessionState::Preflight | SessionState::Starting | SessionState::Running | SessionState::Stopping)
    }

    pub fn on_state_changed(&self, listener: impl Fn(SessionState, SessionState) + Send + 'static) {
        self.listeners.lock().unwrap_or_else(|p| p.into_inner()).push(Box::new(listener));
    }

    pub fn try_transition(&self, to: SessionState) -> bool {
        let from = {
            let mut state = self.lock();
            if !legal(*state, to) {
                return false;
            }
            let from = *state;
            *state = to;
            from
        };
        self.emit(from, to);
        true
    }

    pub fn begin_preflight(&self) -> bool {
        self.try_transition(SessionState::Preflight)
    }

    /// Stopping while busy; already stopped (or already stopping) is success and changes nothing.
    pub fn request_stop(&self) -> bool {
        let state = *self.lock();
        if state == SessionState::Stopping || !matches!(state, SessionState::Preflight | SessionState::Starting | SessionState::Running) {
            return matches!(state, SessionState::Stopping | SessionState::Idle | SessionState::Completed | SessionState::Faulted);
        }
        self.try_transition(SessionState::Stopping)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn emit(&self, from: SessionState, to: SessionState) {
        let listeners = self.listeners.lock().unwrap_or_else(|p| p.into_inner());
        for listener in listeners.iter() {
            listener(from, to);
        }
    }
}

/// Shared machine for the UI and the session host.
pub type SharedSession = Arc<SessionStateMachine>;

fn legal(from: SessionState, to: SessionState) -> bool {
    matches!(
        (from, to),
        (SessionState::Idle, SessionState::Preflight)
            | (SessionState::Idle, SessionState::Recovering)
            | (SessionState::Preflight, SessionState::Starting)
            | (SessionState::Preflight, SessionState::Idle)
            | (SessionState::Preflight, SessionState::Stopping)
            | (SessionState::Preflight, SessionState::Faulted)
            | (SessionState::Starting, SessionState::Running)
            | (SessionState::Starting, SessionState::Stopping)
            | (SessionState::Starting, SessionState::Faulted)
            | (SessionState::Running, SessionState::Stopping)
            | (SessionState::Running, SessionState::Faulted)
            | (SessionState::Stopping, SessionState::Completed)
            | (SessionState::Stopping, SessionState::Faulted)
            | (SessionState::Completed, SessionState::Idle)
            | (SessionState::Faulted, SessionState::Idle)
            | (SessionState::Recovering, SessionState::Idle)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path_and_rejected_duplicates() {
        let machine = SessionStateMachine::new();
        assert_eq!(machine.state(), SessionState::Idle);
        assert!(machine.begin_preflight());
        assert!(machine.try_transition(SessionState::Starting));
        assert!(machine.try_transition(SessionState::Running));
        assert!(!machine.can_start());
        assert!(!machine.begin_preflight());
        assert_eq!(machine.state(), SessionState::Running);
        assert!(machine.try_transition(SessionState::Stopping));
        assert!(machine.try_transition(SessionState::Completed));
        assert!(machine.try_transition(SessionState::Idle));
    }

    #[test]
    fn stop_is_idempotent_and_idle_stop_is_a_no_op() {
        let idle = SessionStateMachine::new();
        assert!(idle.request_stop());
        assert_eq!(idle.state(), SessionState::Idle);

        let machine = SessionStateMachine::new();
        machine.begin_preflight();
        machine.try_transition(SessionState::Starting);
        machine.try_transition(SessionState::Running);
        assert!(machine.request_stop());
        assert_eq!(machine.state(), SessionState::Stopping);
        assert!(machine.request_stop());
        assert_eq!(machine.state(), SessionState::Stopping);
    }

    #[test]
    fn cancel_fault_and_recovery() {
        let machine = SessionStateMachine::new();
        machine.begin_preflight();
        machine.try_transition(SessionState::Starting);
        assert!(machine.try_transition(SessionState::Stopping));
        assert!(machine.try_transition(SessionState::Completed));

        let blocked = SessionStateMachine::new();
        blocked.begin_preflight();
        assert!(blocked.try_transition(SessionState::Idle));
        assert!(blocked.can_start());

        let faulted = SessionStateMachine::new();
        faulted.begin_preflight();
        faulted.try_transition(SessionState::Starting);
        faulted.try_transition(SessionState::Running);
        assert!(faulted.try_transition(SessionState::Faulted));
        assert!(faulted.can_start());
        assert!(faulted.try_transition(SessionState::Idle));

        let recovering = SessionStateMachine::new();
        assert!(recovering.try_transition(SessionState::Recovering));
        assert!(!recovering.can_start());
        assert!(recovering.try_transition(SessionState::Idle));
    }

    #[test]
    fn illegal_transitions_do_not_notify() {
        let machine = SessionStateMachine::new();
        let seen = Arc::new(Mutex::new(None));
        let slot = seen.clone();
        machine.on_state_changed(move |from, to| *slot.lock().unwrap() = Some((from, to)));
        assert!(!machine.try_transition(SessionState::Running));
        assert!(!machine.try_transition(SessionState::Completed));
        assert!(!machine.try_transition(SessionState::Stopping));
        assert!(seen.lock().unwrap().is_none());
        assert!(machine.begin_preflight());
        assert_eq!(*seen.lock().unwrap(), Some((SessionState::Idle, SessionState::Preflight)));
    }

    #[test]
    fn speech_gates_translation_and_a_meeting_must_do_something() {
        let caps = SessionCapabilities::compute(true, false, true, true);
        assert!(caps.is_recording_only());
        assert!(!caps.translation_enabled);
        assert!(!caps.post_meeting_correction_enabled);
        assert!(SessionCapabilities::compute(false, false, true, true).produces_nothing());
        let full = SessionCapabilities::compute(true, true, true, true);
        assert!(full.translation_enabled && full.post_meeting_correction_enabled);
    }

    #[test]
    fn preflight_blocks_on_missing_model_and_skips_speech_when_recording_only() {
        let mut inputs = PreflightInputs {
            dotnet_ok: true,
            speech_worker_ok: true,
            model_ok: false,
            sqlite_ok: true,
            wasapi_device_ok: true,
            output_writable: true,
            disk_ok: true,
            ffmpeg_ok: true,
            ffprobe_ok: true,
            encoder_ok: true,
            capture_target_ok: true,
            ..PreflightInputs::default()
        };
        let blocked = evaluate_preflight(&inputs);
        assert!(blocked.has_blocking());
        assert!(blocked.recording_available);

        inputs.speech_recognition_requested = false;
        inputs.ffmpeg_ok = false;
        let report = evaluate_preflight(&inputs);
        assert!(!report.has_blocking());
        assert!(report.has_warnings());
        assert!(!report.recording_available);
        assert!(report.checks.iter().any(|c| c.name == "Whisper small 模型" && c.severity == PreflightSeverity::Skip));
    }

    #[test]
    fn translation_failure_is_a_warning() {
        let inputs = PreflightInputs {
            dotnet_ok: true,
            speech_worker_ok: true,
            model_ok: true,
            sqlite_ok: true,
            wasapi_device_ok: true,
            output_writable: true,
            disk_ok: true,
            ffmpeg_ok: true,
            ffprobe_ok: true,
            encoder_ok: true,
            capture_target_ok: true,
            translation_enabled: true,
            translation_config_ok: false,
            ..PreflightInputs::default()
        };
        let report = evaluate_preflight(&inputs);
        assert!(!report.has_blocking());
        assert!(!report.translation_available);
        assert!(report.has_warnings());
    }
}
