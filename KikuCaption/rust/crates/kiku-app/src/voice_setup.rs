//! Install and detect push-to-talk: VB-CABLE presence, the app's installed flag, and whether
//! the speech-translation provider can run. The driver is downloaded from VB-Audio at install
//! time and is never bundled.

use crate::state::AppState;
use kiku_audio::{find_vb_cable_input, render_devices as list_render_devices, vb_cable_output_present, RenderDevice};
use kiku_config::api::{resolve_feature, Feature, VoiceProtocol};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::{AppHandle, State};

type Res<T> = Result<T, String>;

/// Official Windows driver pack (donationware), linked from
/// <https://vb-audio.com/Cable/> as "Download and Install VB-CABLE Driver Now!" /
/// "New Package: VBCABLE_Driver_Pack46.zip" (NOV 2026). Checked 2026-12-16.
/// The zip contains `VBCABLE_Setup_x64.exe`. KikuCaption does not redistribute it.
const VB_CABLE_PACK_URL: &str = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip";
const VB_CABLE_HOST: &str = "download.vb-audio.com";
const MAX_PACK_BYTES: u64 = 20 * 1024 * 1024;
const SETUP_EXE: &str = "VBCABLE_Setup_x64.exe";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VoiceSetupStatus {
    pub installed: bool,
    pub enabled: bool,
    pub vb_cable_installed: bool,
    pub vb_cable_device_name: Option<String>,
    pub cable_output_present: bool,
    pub provider_ready: bool,
    pub provider_message: Option<String>,
}

#[tauri::command]
pub(crate) fn voice_setup_status(state: State<AppState>) -> VoiceSetupStatus {
    let settings = state.settings();
    let cable = find_vb_cable_input();
    let (provider_ready, provider_message) = provider_report(&state, &settings);
    VoiceSetupStatus {
        installed: settings.voice_installed,
        enabled: settings.voice_enabled,
        vb_cable_installed: cable.is_some(),
        vb_cable_device_name: cable.map(|d| d.name),
        cable_output_present: vb_cable_output_present(),
        provider_ready,
        provider_message,
    }
}

/// `provider_message` is a stable code the UI translates (`no-provider`, `no-key`, `no-model`,
/// `bad-config`, `azure-component`, `pipeline-asr`, `pipeline-translation`, `pipeline-tts`).
fn provider_report(state: &AppState, settings: &kiku_config::UserSettings) -> (bool, Option<String>) {
    let Some(resolved) = resolve_feature(
        &settings.api_providers,
        &settings.primary_provider_id,
        &settings.api_features,
        Feature::SpeechTranslation,
    ) else {
        return (false, Some("no-provider".into()));
    };
    match resolved.voice_protocol {
        VoiceProtocol::QwenLiveTranslate => {
            if resolved.model.trim().is_empty() {
                return (false, Some("no-model".into()));
            }
            let status = state.feature_status(settings, Feature::SpeechTranslation);
            if !status.config_ok {
                return (false, Some("bad-config".into()));
            }
            if !status.key_ok {
                return (false, Some("no-key".into()));
            }
            (true, None)
        }
        VoiceProtocol::AzureSpeechTranslation => {
            let status = state.feature_status(settings, Feature::SpeechTranslation);
            if !status.config_ok {
                return (false, Some("bad-config".into()));
            }
            if !kiku_voice::azure::runtime_present(&crate::voice::azure_runtime_dir(state)) {
                return (false, Some("azure-component".into()));
            }
            if !status.key_ok {
                return (false, Some("no-key".into()));
            }
            (true, None)
        }
        VoiceProtocol::Pipeline => {
            for (feature, code) in [
                (Feature::Asr, "pipeline-asr"),
                (Feature::Translation, "pipeline-translation"),
                (Feature::Tts, "pipeline-tts"),
            ] {
                if !state.feature_status(settings, feature).ready() {
                    return (false, Some(code.into()));
                }
            }
            (true, None)
        }
    }
}

/// Downloads the official pack, extracts it, and starts `VBCABLE_Setup_x64.exe` elevated.
/// The temp directory is left in place: the installer still needs those files after this returns.
#[tauri::command]
pub(crate) async fn voice_install_vbcable() -> Res<()> {
    if !cfg!(windows) {
        return Err("仅 Windows 可以安装 VB-CABLE。".into());
    }
    let root = std::env::temp_dir().join(format!("kikucaption-vbcable-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&root).map_err(|e| format!("无法创建临时目录：{e}"))?;
    let zip_path = root.join("VBCABLE_Driver_Pack.zip");
    download_pack(&zip_path).await?;
    let unpack = root.join("unpack");
    std::fs::create_dir_all(&unpack).map_err(|e| format!("无法创建临时目录：{e}"))?;
    extract_zip(&zip_path, &unpack)?;
    let setup = find_setup(&unpack).ok_or_else(|| format!("安装包里没有 {SETUP_EXE}。"))?;
    launch_elevated(&setup)
}

#[tauri::command]
pub(crate) fn voice_set_installed(app: AppHandle, state: State<AppState>, installed: bool) -> Res<()> {
    let mut settings = state.settings();
    settings.voice_installed = installed;
    if !installed {
        settings.voice_enabled = false;
    }
    state.store_settings(settings)?;
    if !installed {
        crate::voice::shutdown(&app);
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn render_devices() -> Res<Vec<RenderDevice>> {
    list_render_devices().map_err(|e| e.to_string())
}

async fn download_pack(dest: &Path) -> Res<()> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(5))
        .timeout(Duration::from_secs(120))
        .user_agent("KikuCaption")
        .build()
        .map_err(|e| format!("下载失败：{e}"))?;
    let response = client.get(VB_CABLE_PACK_URL).send().await.map_err(|e| format!("下载失败：{e}"))?;
    let final_url = response.url().clone();
    if final_url.scheme() != "https" || final_url.host_str() != Some(VB_CABLE_HOST) {
        return Err("下载被重定向到非官方地址，已中止。".into());
    }
    if !response.status().is_success() {
        return Err(format!("下载失败：HTTP {}", response.status()));
    }
    if response.content_length().is_some_and(|n| n > MAX_PACK_BYTES) {
        return Err("安装包过大，已中止。".into());
    }
    let bytes = response.bytes().await.map_err(|e| format!("下载失败：{e}"))?;
    if bytes.len() as u64 > MAX_PACK_BYTES {
        return Err("安装包过大，已中止。".into());
    }
    tokio::fs::write(dest, &bytes).await.map_err(|e| format!("无法保存安装包：{e}"))
}

fn extract_zip(zip_path: &Path, dest: &Path) -> Res<()> {
    let file = std::fs::File::open(zip_path).map_err(|e| format!("无法打开安装包：{e}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("无法解压安装包：{e}"))?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| format!("无法解压安装包：{e}"))?;
        let Some(rel) = entry.enclosed_name() else {
            return Err("安装包包含不安全的路径，已中止。".into());
        };
        let out = dest.join(&rel);
        if entry.is_dir() {
            std::fs::create_dir_all(&out).map_err(|e| format!("无法解压安装包：{e}"))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法解压安装包：{e}"))?;
        }
        let mut file = std::fs::File::create(&out).map_err(|e| format!("无法解压安装包：{e}"))?;
        std::io::copy(&mut entry, &mut file).map_err(|e| format!("无法解压安装包：{e}"))?;
    }
    Ok(())
}

fn find_setup(dir: &Path) -> Option<PathBuf> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let matches = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(SETUP_EXE));
            if matches {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(windows)]
fn launch_elevated(exe: &Path) -> Res<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
        value.encode_wide().chain(std::iter::once(0)).collect()
    }

    let operation = wide(std::ffi::OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let directory = exe.parent().map(|p| wide(p.as_os_str())).unwrap_or_else(|| vec![0]);
    // The pointers stay valid for this call. `runas` asks Windows for an elevated setup process.
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            directory.as_ptr(),
            SW_SHOWNORMAL,
        )
    };
    if (rc as isize) > 32 {
        Ok(())
    } else {
        Err(format!("无法以管理员身份启动安装程序（代码 {}）。如果取消了权限提示，请再试一次。", rc as isize))
    }
}

#[cfg(not(windows))]
fn launch_elevated(_exe: &Path) -> Res<()> {
    Err("仅 Windows 可以安装 VB-CABLE。".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn extract_finds_a_nested_setup_and_rejects_zip_slip() {
        let dir = tempfile::tempdir().unwrap();
        let packed = dir.path().join("pack.zip");
        write_zip(&packed, &[("driver/VBCABLE_Setup_x64.exe", b"MZ")]);
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        extract_zip(&packed, &dest).unwrap();
        let setup = find_setup(&dest).unwrap();
        assert!(setup.ends_with("VBCABLE_Setup_x64.exe"));
        assert_eq!(std::fs::read(&setup).unwrap(), b"MZ");

        let slipped = dir.path().join("slip.zip");
        write_zip(&slipped, &[("../evil.exe", b"no")]);
        let bad = dir.path().join("bad");
        std::fs::create_dir_all(&bad).unwrap();
        let err = extract_zip(&slipped, &bad).unwrap_err();
        assert!(err.contains("不安全"), "{err}");
    }
}
