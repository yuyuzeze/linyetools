//! Pre-meeting materials (会前资料) in the app: reading the files the user drops into the start
//! dialog, asking the configured cloud API for terms, the live preview of how those terms merge
//! into the active dictionary, and the temporary terms a meeting starts with.
//!
//! Nothing here stores the pasted or extracted text: a meeting keeps only the terms the user
//! ticked (`<meeting dir>/materials.json`, see `kiku_storage::materials`).

use crate::state::AppState;
use kiku_ai::materials::{self, ExtractedTerm};
use kiku_config::api::Feature;
use kiku_core::materials::{MeetingTerm, MergePlan, merge};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::{AppHandle, State};

type Res<T> = Result<T, String>;

/// One term of the start dialog's checklist, as the UI sends it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialInput {
    pub name: String,
    /// Forms a recognizer is likely to produce instead of `name`. Kept as hints for the minutes
    /// and the translation; they never change a caption.
    #[serde(default)]
    pub heard: Vec<String>,
    /// 「同时存入词典」: also add it to the active user dictionary (it then persists).
    #[serde(default)]
    pub save_to_dictionary: bool,
}

impl MaterialInput {
    /// The term as the meeting keeps it: the name with its heard hints.
    fn term(&self) -> MeetingTerm {
        MeetingTerm { name: self.name.clone(), heard: self.heard.clone() }
    }
}

/// The text of one file, as the dialog shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaterialText {
    text: String,
    /// Characters kept (at most [`materials::MAX_MATERIAL_CHARS`]).
    chars: usize,
    truncated: bool,
}

/// Reads one `.txt` / `.md` / `.docx` / `.pptx` locally. The file never leaves the machine.
#[tauri::command]
pub(crate) async fn materials_read_file(path: String) -> Res<MaterialText> {
    let path = PathBuf::from(path);
    let (text, truncated) = tokio::task::spawn_blocking(move || materials::extract_file(&path))
        .await
        .map_err(|e| e.to_string())??;
    Ok(MaterialText { chars: text.chars().count(), text, truncated })
}

/// 「提取术语」: sends the text to the meeting-summary provider and returns the terms it found.
/// The Summary feature's provider, model and key are used; nothing else is configured.
#[tauri::command]
pub(crate) async fn materials_extract_terms(state: State<'_, AppState>, text: String) -> Res<Vec<ExtractedTerm>> {
    let settings = state.settings();
    state.sync_api_settings(&settings);
    if !state.feature_status(&settings, Feature::Summary).ready() {
        return Err("NoApi: 未配置会议要点（纪要）API，无法自动提取术语；请手动输入。".into());
    }
    let model = state.summary.read().unwrap_or_else(|p| p.into_inner()).model.clone();
    let client = kiku_ai::ChatClient::new(state.summary.clone(), state.feature_keys(Feature::Summary));
    materials::extract_terms(&client, &model, &text)
        .await
        .map_err(|e| format!("{}: {}", e.code.as_str(), e.message))
}

/// How the ticked terms merge into the active dictionary of this meeting's recognition language:
/// what is already there, what fits, and how many are over the limit. Called on every edit.
#[tauri::command]
pub(crate) fn materials_preview(state: State<AppState>, items: Vec<MaterialInput>) -> Res<MergePlan> {
    let settings = state.settings();
    let language = kiku_core::effective_recognition_language(
        settings.caption_mode,
        &settings.recognition_language,
        &settings.local_recognition_language,
    );
    let options = state.provider_for(&settings).for_language(&language);
    let terms: Vec<MeetingTerm> = items.iter().map(MaterialInput::term).collect();
    Ok(merge(&options.hotwords, &terms))
}

/// Manual entry: one term per line, the same formats as the dictionary paste (`hotword`,
/// `hotword<TAB>replacement`, `hotword = replacement`). A two-part line is the heard form and its
/// correct spelling: the spelling is the term, the other form is kept as a hint. Blank and `#`
/// lines are skipped.
#[tauri::command]
pub(crate) fn materials_parse_lines(text: String) -> Res<Vec<MaterialInput>> {
    Ok(text
        .lines()
        .filter_map(kiku_core::materials::parse_line)
        .map(|term| MaterialInput { name: term.name, heard: term.heard, save_to_dictionary: false })
        .collect())
}

/// The meeting's temporary terms from the dialog's ticked terms. Items marked 「同时存入词典」 are
/// added to the active user dictionary first (built-in → copied to 「我的词典」), so they persist;
/// everything else is layered after that dictionary for this meeting only. The heard forms stay
/// with their terms as hints for the minutes and the translation.
pub(crate) fn prepare(state: &AppState, items: &[MaterialInput], language: &str) -> Vec<MeetingTerm> {
    if items.is_empty() {
        return Vec::new();
    }
    let to_save: Vec<String> = items.iter().filter(|item| item.save_to_dictionary).map(|item| item.name.clone()).collect();
    if !to_save.is_empty() {
        let dictionary_language = crate::minutes::dictionary_language(language, &state.settings());
        match crate::minutes::add_to_active_dictionary(state, &dictionary_language, &to_save) {
            Ok(Some(name)) => tracing::info!(dictionary = %name, terms = to_save.len(), "materials terms added to the dictionary"),
            Ok(None) => {}
            Err(e) => tracing::warn!(error = %e, "materials terms were not added to the dictionary"),
        }
    }
    let settings = state.settings();
    let options = state.provider_for(&settings).for_language(language);
    let terms: Vec<MeetingTerm> = items.iter().map(MaterialInput::term).collect();
    merge(&options.hotwords, &terms).temp
}

/// Opens the native file picker (multiple files) and returns the chosen paths.
#[tauri::command]
pub(crate) async fn materials_pick_files(app: AppHandle) -> Res<Vec<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // The dialog is modal and runs its own message loop: it has to be on the UI thread.
    app.run_on_main_thread(move || {
        let _ = tx.send(pick_files());
    })
    .map_err(|e| e.to_string())?;
    Ok(rx.await.unwrap_or_default())
}

#[cfg(windows)]
fn pick_files() -> Vec<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = "会前资料 (*.txt, *.md, *.docx, *.pptx)\0*.txt;*.md;*.docx;*.pptx\0\0".encode_utf16().collect();
    let title: Vec<u16> = "选择会前资料\0".encode_utf16().collect();
    let mut buffer = vec![0u16; 32 * 1024];
    let mut options = OPENFILENAMEW { lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32, ..Default::default() };
    options.lpstrFilter = filter.as_ptr();
    options.lpstrFile = buffer.as_mut_ptr();
    options.nMaxFile = buffer.len() as u32;
    options.lpstrTitle = title.as_ptr();
    options.Flags =
        OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_ALLOWMULTISELECT | OFN_NOCHANGEDIR | OFN_HIDEREADONLY;
    if unsafe { GetOpenFileNameW(&mut options) } == 0 {
        return Vec::new();
    }
    // One file: `path\0\0`. Several: `dir\0name1\0name2\0\0`.
    let mut parts: Vec<String> = Vec::new();
    for chunk in buffer.split(|unit| *unit == 0) {
        if chunk.is_empty() {
            break;
        }
        parts.push(String::from_utf16_lossy(chunk));
    }
    match parts.split_first() {
        Some((first, [])) => vec![first.clone()],
        Some((dir, names)) => names.iter().map(|name| std::path::Path::new(dir).join(name).to_string_lossy().into_owned()).collect(),
        None => Vec::new(),
    }
}

/// NSOpenPanel, multiple selection, same file types as the Windows filter. Must run on the main
/// thread (the caller dispatches it there with `run_on_main_thread`).
#[cfg(target_os = "macos")]
fn pick_files() -> Vec<String> {
    use objc2::rc::Retained;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString};
    use objc2_uniform_type_identifiers::UTType;

    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("file picker requested off the main thread");
        return Vec::new();
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(true);
    panel.setTitle(Some(&NSString::from_str("选择会前资料")));
    panel.setMessage(Some(&NSString::from_str("会前资料 (*.txt, *.md, *.docx, *.pptx)")));
    let types: Vec<Retained<UTType>> = ["txt", "md", "docx", "pptx"]
        .iter()
        .filter_map(|ext| UTType::typeWithFilenameExtension(&NSString::from_str(ext)))
        .collect();
    if !types.is_empty() {
        panel.setAllowedContentTypes(&NSArray::from_retained_slice(&types));
    }
    if panel.runModal() != NSModalResponseOK {
        return Vec::new();
    }
    panel.URLs().iter().filter_map(|url| url.path()).map(|p| p.to_string()).collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn pick_files() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dialog_sends_a_name_its_heard_forms_and_the_dictionary_flag() {
        let items: Vec<MaterialInput> =
            serde_json::from_str(r#"[{"name":"Claude","heard":["クロード"],"saveToDictionary":true},{"name":"KIKU"}]"#).unwrap();
        assert_eq!(items[0].term(), MeetingTerm { name: "Claude".into(), heard: vec!["クロード".into()] });
        assert!(items[0].save_to_dictionary);
        assert!(items[1].heard.is_empty() && !items[1].save_to_dictionary);
    }

    #[test]
    fn heard_forms_stay_as_hints_and_never_become_entries() {
        let item = MaterialInput { name: "Claude".into(), heard: vec!["クロード".into()], save_to_dictionary: false };
        // What the preview and the meeting merge see: the term is a hotword, the heard form is a
        // hint that takes no slot and rewrites nothing.
        let plan = merge(&[], &[item.term()]);
        assert_eq!(plan.hotwords, vec!["Claude"]);
        assert_eq!(plan.temp, vec![MeetingTerm { name: "Claude".into(), heard: vec!["クロード".into()] }]);
        // A term the active dictionary already has adds nothing.
        let plan = merge(&["claude".to_string()], &[item.term()]);
        assert_eq!((plan.hotwords.len(), plan.states), (1, vec![kiku_core::materials::TermState::Present]));
    }

    #[test]
    fn manual_lines_use_the_dictionary_paste_formats() {
        let parsed = materials_parse_lines("施策\nジェミニ = Gemini\nクロードコード\tClaude Code\n# note\n\n クロード :2.5 ".into()).unwrap();
        assert_eq!(
            parsed,
            vec![
                MaterialInput { name: "施策".into(), heard: vec![], save_to_dictionary: false },
                MaterialInput { name: "Gemini".into(), heard: vec!["ジェミニ".into()], save_to_dictionary: false },
                MaterialInput { name: "Claude Code".into(), heard: vec!["クロードコード".into()], save_to_dictionary: false },
                MaterialInput { name: "クロード".into(), heard: vec![], save_to_dictionary: false },
            ]
        );
    }
}
