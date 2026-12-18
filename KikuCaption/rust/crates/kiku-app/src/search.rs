//! Spotlight search across every meeting. Captions stay in sync inside the store; minutes and
//! speaker names are files, copied into the index when their mtime changes.

use crate::host;
use crate::state::AppState;
use kiku_ai::minutes::{Minutes, Topic};
use kiku_core::id_n;
use kiku_storage::{KIND_MINUTES, KIND_SPEAKER, SearchHit, SideDoc};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::UNIX_EPOCH;
use tauri::State;
use uuid::Uuid;

type Res<T> = Result<T, String>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchHitView {
    session_id: String,
    started_at: String,
    meeting_title: String,
    kind: String,
    section: String,
    source_id: String,
    start_ms: u64,
    speaker: Option<String>,
    speaker_name: Option<String>,
    before: String,
    matched: String,
    after: String,
}

impl From<SearchHit> for SearchHitView {
    fn from(h: SearchHit) -> Self {
        Self {
            session_id: h.session_id,
            started_at: h.started_at,
            meeting_title: h.meeting_title,
            kind: h.kind,
            section: h.section,
            source_id: h.source_id,
            start_ms: h.start_ms,
            speaker: h.speaker,
            speaker_name: h.speaker_name,
            before: h.before,
            matched: h.matched,
            after: h.after,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchPageView {
    hits: Vec<SearchHitView>,
    has_more: bool,
    /// The meeting that is running, when one is. History meetings cannot be opened until it stops.
    live_session_id: Option<String>,
}

/// `offset` skips that many hits (page size is fixed in the store). An empty query returns nothing.
#[tauri::command]
pub(crate) async fn search_meetings(
    state: State<'_, AppState>,
    query: String,
    offset: Option<i64>,
) -> Res<SearchPageView> {
    let live_session_id = live_id(&state);
    if query.trim().is_empty() {
        return Ok(SearchPageView {
            hits: Vec::new(),
            has_more: false,
            live_session_id,
        });
    }
    refresh(&state)?;
    let page = state
        .store
        .search(&query, offset.unwrap_or(0))
        .map_err(|e| e.to_string())?;
    Ok(SearchPageView {
        hits: page.hits.into_iter().map(SearchHitView::from).collect(),
        has_more: page.has_more,
        live_session_id,
    })
}

fn live_id(state: &AppState) -> Option<String> {
    host::live_session_id(state).map(|id| id_n(&id))
}

fn refresh(state: &AppState) -> Res<()> {
    let sessions = state.store.search_sessions().map_err(|e| e.to_string())?;
    for session in sessions {
        sync_minutes(state, session.id, &session.directory)?;
        sync_speakers(state, session.id, &session.directory)?;
    }
    Ok(())
}

fn sync_minutes(state: &AppState, id: Uuid, directory: &str) -> Res<()> {
    let dir = Path::new(directory);
    let path = kiku_ai::minutes::minutes_path(dir);
    let mtime = mtime_ns(&path);
    if state
        .store
        .side_mtime(id, KIND_MINUTES)
        .map_err(|e| e.to_string())?
        == Some(mtime)
    {
        return Ok(());
    }
    let docs = kiku_ai::minutes::load(dir)
        .map(|m| minutes_docs(&m))
        .unwrap_or_default();
    state
        .store
        .set_side_docs(id, KIND_MINUTES, mtime, &docs)
        .map_err(|e| e.to_string())
}

fn sync_speakers(state: &AppState, id: Uuid, directory: &str) -> Res<()> {
    let dir = Path::new(directory);
    let path = dir.join("speakers.json");
    let mtime = mtime_ns(&path);
    if state
        .store
        .side_mtime(id, KIND_SPEAKER)
        .map_err(|e| e.to_string())?
        == Some(mtime)
    {
        return Ok(());
    }
    let docs = speaker_docs(&kiku_storage::load_speaker_names(dir));
    state
        .store
        .set_side_docs(id, KIND_SPEAKER, mtime, &docs)
        .map_err(|e| e.to_string())
}

fn mtime_ns(path: &Path) -> i64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    let Ok(modified) = meta.modified() else {
        return 0;
    };
    modified
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn speaker_docs(names: &HashMap<String, String>) -> Vec<SideDoc> {
    let mut docs = Vec::new();
    for (label, name) in names {
        let name = name.trim();
        if label.trim().is_empty() || name.is_empty() {
            continue;
        }
        docs.push(SideDoc {
            source_id: label.clone(),
            section: "name".into(),
            start_ms: 0,
            speaker: Some(label.clone()),
            body: name.to_string(),
        });
    }
    docs
}

/// Fields the search box looks through. Blank strings are left out.
fn minutes_docs(m: &Minutes) -> Vec<SideDoc> {
    let mut out = Vec::new();
    push(&mut out, "title", "title", 0, &m.title);
    push(&mut out, "summary", "summary", 0, &m.summary);
    for (i, topic) in m.topics.iter().enumerate() {
        push_topic(&mut out, i, topic);
    }
    for (i, line) in m.conclusions.iter().enumerate() {
        push(&mut out, &format!("conclusion:{i}"), "conclusion", 0, line);
    }
    for (i, todo) in m.todos.iter().enumerate() {
        let mut parts = Vec::new();
        for part in [
            todo.task.as_str(),
            todo.owner.as_str(),
            todo.due.as_deref().unwrap_or(""),
        ] {
            if !part.trim().is_empty() {
                parts.push(part.trim());
            }
        }
        push(&mut out, &format!("todo:{i}"), "todo", 0, &parts.join(" "));
    }
    for (i, step) in m.steps.iter().enumerate() {
        push(&mut out, &format!("step:{i}"), "step", step.time, &step.text);
    }
    for (i, qa) in m.qa.iter().enumerate() {
        let mut parts = Vec::new();
        for part in [qa.question.as_str(), qa.answer.as_str(), qa.asker.as_str()] {
            if !part.trim().is_empty() {
                parts.push(part.trim());
            }
        }
        push(&mut out, &format!("qa:{i}"), "qa", qa.time, &parts.join(" "));
    }
    for (i, term) in m.terms.iter().enumerate() {
        let mut parts = Vec::new();
        if !term.name.trim().is_empty() {
            parts.push(term.name.trim());
        }
        if !term.note.trim().is_empty() {
            parts.push(term.note.trim());
        }
        for heard in &term.heard {
            if !heard.trim().is_empty() {
                parts.push(heard.trim());
            }
        }
        push(&mut out, &format!("term:{i}"), "term", 0, &parts.join(" "));
    }
    out
}

fn push_topic(out: &mut Vec<SideDoc>, i: usize, topic: &Topic) {
    push(
        out,
        &format!("topic:{i}:title"),
        "topic",
        topic.start,
        &topic.title,
    );
    push(
        out,
        &format!("topic:{i}:summary"),
        "topic",
        topic.start,
        &topic.summary,
    );
    for (j, point) in topic.points.iter().enumerate() {
        let at = topic
            .point_times
            .get(j)
            .copied()
            .filter(|ms| *ms > 0)
            .unwrap_or(topic.start);
        push(out, &format!("topic:{i}:point:{j}"), "point", at, point);
    }
    let Some(fish) = topic.fishbone.as_ref() else {
        return;
    };
    push(
        out,
        &format!("topic:{i}:fishbone"),
        "fishbone",
        topic.start,
        &fish.head,
    );
    for (b, bone) in fish.bones.iter().enumerate() {
        push(
            out,
            &format!("topic:{i}:fishbone:{b}:cat"),
            "fishbone",
            topic.start,
            &bone.category,
        );
        for (k, item) in bone.items.iter().enumerate() {
            push(
                out,
                &format!("topic:{i}:fishbone:{b}:{k}"),
                "fishbone",
                topic.start,
                item,
            );
        }
    }
}

fn push(out: &mut Vec<SideDoc>, source_id: &str, section: &str, start_ms: u64, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    out.push(SideDoc {
        source_id: source_id.to_string(),
        section: section.to_string(),
        start_ms,
        speaker: None,
        body: text.to_string(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiku_ai::minutes::{Bone, Fishbone, Point, Qa, Term, Todo, Topic};

    #[test]
    fn minutes_docs_cover_title_summary_topics_conclusions_todos_terms_steps_and_qa() {
        let minutes = Minutes {
            title: "产品评审".into(),
            summary: "讨论了路线图".into(),
            topics: vec![Topic {
                start: 12_000,
                title: "发布窗口".into(),
                summary: "需要延期".into(),
                points: vec!["延期上线".into(), "   ".into()],
                point_times: vec![15_000],
                fishbone: Some(Fishbone {
                    head: "进度落后".into(),
                    bones: vec![Bone {
                        category: "人员".into(),
                        items: vec!["缺测试".into()],
                    }],
                }),
                ..Topic::default()
            }],
            steps: vec![Point { text: "先备份".into(), line: 4, time: 8_000 }],
            qa: vec![Qa {
                question: "要备份吗".into(),
                answer: "要".into(),
                asker: "{S2}".into(),
                line: 5,
                time: 9_000,
            }],
            conclusions: vec!["同意延期".into(), " ".into()],
            todos: vec![Todo {
                task: "写用户指南".into(),
                owner: "{S1}".into(),
                due: Some("周五".into()),
            }],
            terms: vec![Term {
                name: "声纹".into(),
                note: "说话人模型".into(),
                heard: vec!["声问".into()],
            }],
            ..Minutes::default()
        };
        let docs = minutes_docs(&minutes);
        let body = |section: &str| -> Vec<&str> {
            docs.iter()
                .filter(|d| d.section == section)
                .map(|d| d.body.as_str())
                .collect()
        };
        assert_eq!(body("title"), vec!["产品评审"]);
        assert_eq!(body("summary"), vec!["讨论了路线图"]);
        assert_eq!(body("topic"), vec!["发布窗口", "需要延期"]);
        assert_eq!(body("point"), vec!["延期上线"]);
        assert_eq!(body("step"), vec!["先备份"]);
        assert_eq!(docs.iter().find(|d| d.section == "step").unwrap().start_ms, 8_000);
        assert_eq!(body("qa"), vec!["要备份吗 要 {S2}"]);
        assert_eq!(docs.iter().find(|d| d.section == "qa").unwrap().start_ms, 9_000);
        assert_eq!(
            docs.iter().find(|d| d.section == "point").unwrap().start_ms,
            15_000
        );
        assert_eq!(body("conclusion"), vec!["同意延期"]);
        assert_eq!(body("todo"), vec!["写用户指南 {S1} 周五"]);
        assert_eq!(body("term"), vec!["声纹 说话人模型 声问"]);
        assert!(body("fishbone").contains(&"缺测试"));
        assert!(docs.iter().all(|d| !d.body.trim().is_empty()));
    }
}
