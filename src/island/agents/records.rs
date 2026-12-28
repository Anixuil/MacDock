//! Parse user-enabled sources without retaining prompts, responses, tool
//! arguments or reasoning text. Missing lifecycle events stay unknown.
use super::model::{folder, short, stamp, Host, Key, Phase, Session, Source};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct LocalLimit {
    pub minutes: i64,
    pub used: f64,
    pub reset: i64,
}

#[derive(Clone, Default)]
pub(super) struct Stream {
    pub row: Option<Session>,
    pub limits: Vec<LocalLimit>,
    pub last_usage: i64,
    custom_title: bool,
    has_turn: bool,
    pending_call: Option<String>,
}

fn time(v: &Value, fallback: i64) -> i64 {
    for field in ["timestamp", "time", "created_at", "updatedAt"] {
        if let Some(ts) = stamp(&v[field]) {
            return ts;
        }
        if let Some(ts) = v[field].as_f64().filter(|v| (1.0..10_000_000_000.0).contains(v)) {
            return ts as i64;
        }
    }
    fallback
}

fn model(row: &mut Session, field: &Value) {
    if let Some(value) = field.as_str().filter(|s| !s.is_empty() && !s.starts_with('<')) {
        row.model = short(&crate::ai_usage::model_name(value), 64);
    }
}

fn project(row: &mut Session, field: &Value) {
    if let Some(value) = field.as_str().filter(|s| !s.trim().is_empty()) {
        row.project = folder(value);
    }
}

fn finish(row: &mut Session, text: &Value, now: i64) {
    let needs_reply = text
        .as_str()
        .map(str::trim_end)
        .is_some_and(|s| s.ends_with(['?', '？', '↩']));
    row.finish(if needs_reply { Phase::Ready } else { Phase::Done }, now);
}

fn quota(v: &Value) -> Option<LocalLimit> {
    let used = v["used_percent"].as_f64()?;
    let minutes = v["window_minutes"].as_i64()?;
    if !(0.0..=100.0).contains(&used) || !(1..=525_600).contains(&minutes) {
        return None;
    }
    Some(LocalLimit {
        used,
        minutes,
        reset: stamp(&v["resets_at"]).unwrap_or(0),
    })
}

fn codex_origin(v: &Value) -> Host {
    match v.as_str().unwrap_or_default() {
        "Codex Desktop" | "codex_desktop" | "ChatGPT Desktop" => Host::Desktop,
        "codex_vscode" => Host::Editor,
        "codex_cli_rs" | "codex_cli" => Host::Terminal,
        _ => Host::Unknown,
    }
}

impl Stream {
    pub(super) fn apply(&mut self, source: Source, fallback_id: &str, v: &Value, modified: i64) {
        let Some(kind) = v["type"].as_str().or_else(|| v["message"]["type"].as_str()) else {
            return;
        };
        if v["isSidechain"] == true {
            return;
        }
        let id = if source == Source::Codex {
            if kind == "session_meta" {
                if v["payload"]["source"].get("subagent").is_some() {
                    return;
                }
                v["payload"]["id"].as_str()
            } else {
                self.row.as_ref().map(|r| r.key.id.as_str())
            }
        } else {
            v["sessionId"]
                .as_str()
                .or_else(|| v["session_id"].as_str())
                .or(Some(fallback_id))
        };
        let Some(key) = id.and_then(|id| Key::new(source, id)) else {
            return;
        };
        if self.row.as_ref().is_some_and(|row| row.key != key) {
            return;
        }
        let row = self.row.get_or_insert_with(|| Session::new(key));
        let now = time(v, modified);
        project(row, &v["cwd"]);
        match kind {
            "custom-title" | "ai-title" => {
                let custom = kind == "custom-title";
                let title = if custom { &v["customTitle"] } else { &v["aiTitle"] };
                if let Some(value) = title.as_str().filter(|s| !s.trim().is_empty()) {
                    if custom || !self.custom_title {
                        row.title = short(value, 120);
                        self.custom_title |= custom;
                    }
                }
                return;
            }
            _ => {}
        }
        if now < row.updated {
            return;
        }
        match source {
            Source::Codex => {
                let p = &v["payload"];
                let turn = p["turn_id"].as_str();
                match kind {
                    "session_meta" => {
                        row.host = codex_origin(&p["originator"]);
                        project(row, &p["cwd"]);
                        if let Some(title) = p["thread_name"].as_str() {
                            row.title = short(title, 120);
                        }
                    }
                    "turn_context" => {
                        project(row, &p["cwd"]);
                        model(row, &p["model"]);
                        if let Some(id) = turn {
                            row.turn = short(id, 100);
                        }
                    }
                    "event_msg" => match p["type"].as_str() {
                        Some("task_started" | "turn_started") => {
                            row.begin(turn, now, false);
                            self.has_turn = true;
                            self.pending_call = None;
                        }
                        Some("user_message") => {
                            if row.phase != Phase::Running {
                                row.begin(turn, now, true);
                            }
                            row.user_turn = true;
                            row.updated = now;
                        }
                        Some("task_complete" | "turn_completed") => {
                            if turn.is_some_and(|id| !row.turn.is_empty() && row.turn != id && self.has_turn)
                            {
                                return;
                            }
                            finish(row, &p["last_agent_message"], now);
                            self.has_turn = false;
                            self.pending_call = None;
                        }
                        Some("turn_aborted" | "interrupted") => row.finish(Phase::Idle, now),
                        Some("turn_failed" | "task_failed") => row.finish(Phase::Failed, now),
                        Some("thread_name_updated") => {
                            if let Some(title) = p["thread_name"].as_str() {
                                row.title = short(title, 120);
                            }
                        }
                        Some("token_count") => {
                            let limits = &p["rate_limits"];
                            let parsed: Vec<_> = ["primary", "secondary"]
                                .into_iter()
                                .filter_map(|s| quota(&limits[s]))
                                .collect();
                            if !parsed.is_empty() && now >= self.last_usage {
                                self.last_usage = now;
                                self.limits = parsed;
                            }
                            if row.phase == Phase::Running {
                                row.updated = now;
                            }
                        }
                        Some(
                            "request_user_input" | "exec_approval_request" | "apply_patch_approval_request",
                        ) => {
                            row.phase = Phase::Waiting;
                            row.updated = now;
                            row.tool = short(p["type"].as_str().unwrap_or_default(), 64);
                        }
                        _ => {}
                    },
                    "response_item" => {
                        let call = p["call_id"].as_str();
                        match p["type"].as_str() {
                            Some("function_call" | "custom_tool_call") => {
                                let name = p["name"].as_str().unwrap_or_default();
                                let asks = matches!(
                                    name.rsplit('.').next(),
                                    Some("request_user_input" | "ask_user")
                                );
                                if asks || self.pending_call.is_none() {
                                    row.tool = short(name, 64);
                                    row.phase = if asks { Phase::Waiting } else { Phase::Running };
                                    row.updated = now;
                                }
                                if asks {
                                    self.pending_call = call.map(|id| short(id, 150));
                                }
                            }
                            Some("function_call_output" | "custom_tool_call_output") => {
                                if self.pending_call.is_none() || self.pending_call.as_deref() == call {
                                    self.pending_call = None;
                                    row.finish(Phase::Running, now);
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            Source::Claude => {
                match v["entrypoint"].as_str() {
                    Some("claude-vscode") => row.host = Host::Editor,
                    Some("claude-desktop") => row.host = Host::Desktop,
                    Some("cli") => row.host = Host::Terminal,
                    _ => {}
                }
                let message = &v["message"];
                let parts = message["content"].as_array();
                match kind {
                    "user" if v["isMeta"] != true => {
                        if parts.is_some_and(|a| a.iter().any(|part| part["type"] == "tool_result")) {
                            row.finish(Phase::Running, now);
                        } else {
                            row.begin(v["uuid"].as_str(), now, true);
                        }
                    }
                    "assistant" => {
                        model(row, &message["model"]);
                        if v["isApiErrorMessage"] == true {
                            row.finish(Phase::Failed, now);
                        } else if let Some(tool) =
                            parts.and_then(|a| a.iter().rev().find(|part| part["type"] == "tool_use"))
                        {
                            row.tool = short(tool["name"].as_str().unwrap_or(""), 64);
                            row.phase = match row.tool.as_str() {
                                "AskUserQuestion" | "ExitPlanMode" => Phase::Waiting,
                                _ => Phase::Running,
                            };
                            row.updated = now;
                        } else if matches!(
                            message["stop_reason"].as_str(),
                            Some("end_turn" | "stop_sequence" | "max_tokens")
                        ) || parts.is_some_and(|a| a.iter().any(|part| part["type"] == "text"))
                        {
                            let text = parts.and_then(|a| a.iter().rev().find_map(|p| p.get("text")));
                            finish(row, text.unwrap_or(&Value::Null), now);
                        }
                    }
                    "result" => row.finish(
                        if v["is_error"] == true {
                            Phase::Failed
                        } else {
                            Phase::Done
                        },
                        now,
                    ),
                    "system" if v["subtype"] == "turn_duration" && row.phase == Phase::Running => {
                        row.finish(Phase::Done, now)
                    }
                    _ => {}
                }
            }
            Source::WorkBuddy | Source::CodeBuddy => {
                row.host = if source == Source::WorkBuddy {
                    Host::Desktop
                } else {
                    Host::Terminal
                };
                let data = &v["providerData"];
                model(row, data.get("requestModelName").unwrap_or(&data["model"]));
                match (kind, v["role"].as_str()) {
                    ("message", Some("user")) => row.begin(v["id"].as_str(), now, true),
                    ("message", Some("assistant")) if v["status"] == "completed" => {
                        row.finish(Phase::Done, now)
                    }
                    ("message", Some("assistant")) | ("reasoning" | "function_call_result", _) => {
                        row.finish(Phase::Running, now)
                    }
                    ("function_call", _) => {
                        row.tool = short(v["name"].as_str().unwrap_or(""), 64);
                        row.phase = if v["status"] == "waiting" {
                            Phase::Waiting
                        } else {
                            Phase::Running
                        };
                        row.updated = now;
                    }
                    _ => {}
                }
            }
            Source::Kimi => {
                row.host = Host::Terminal;
                match kind {
                    "turn.prompt" | "TurnBegin" => row.begin(v["turn_id"].as_str(), now, true),
                    "turn.ended" | "TurnEnd" => row.finish(Phase::Done, now),
                    "turn.failed" | "TurnError" => row.finish(Phase::Failed, now),
                    "interaction.request" | "ApprovalRequest" | "QuestionRequest" => {
                        row.finish(Phase::Waiting, now)
                    }
                    "interaction.resolved" | "ApprovalResponse" | "QuestionResponse" => {
                        row.finish(Phase::Running, now)
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

pub(super) fn dsh_checkpoint(id: &str, v: &Value, modified: i64) -> Option<Session> {
    let record = v.get("record")?;
    let rows = record.get("rows")?;
    let boundary = &rows["turnBoundary"]["val"];
    let metadata = &rows["sessionListMetadata"]["val"];
    if v["version"].as_u64()? < 3 || metadata["blank"].as_bool()? {
        return None;
    }
    let mut row = Session::new(Key::new(Source::DeepSeek, id)?);
    row.host = Host::Desktop;
    row.turn = boundary["lastTurn"].as_u64()?.to_string();
    row.user_turn = metadata["lastPromptAt"].is_number();
    row.title = short(rows["title"]["val"].as_str().unwrap_or(""), 120);
    project(&mut row, &record["identity"]["cwd"]);
    model(&mut row, &rows["modelSelection"]["val"]["lastUsed"]["model"]);
    let waiting = rows["userQuestions"]["val"]["questions"]["active"]
        .as_array()
        .is_some_and(|list| list.iter().any(|q| q["state"] == "open"));
    row.phase = if waiting {
        Phase::Waiting
    } else if boundary["openTurnStartSeq"].is_number() {
        Phase::Running
    } else {
        Phase::Done
    };
    row.updated = modified;
    Some(row)
}

#[derive(Default)]
pub(super) struct DshPending(BTreeMap<String, String>);

impl DshPending {
    pub(super) fn apply(&mut self, v: &Value) {
        let id = v["data"]["id"].as_str();
        match (v["type"].as_str(), id) {
            (Some("approval/asked"), Some(id)) if self.0.len() < 128 => {
                self.0.insert(
                    short(id, 160),
                    short(v["data"]["toolName"].as_str().unwrap_or(""), 64),
                );
            }
            (Some("approval/decided"), Some(id)) => {
                self.0.remove(id);
            }
            (Some("turn/start" | "turn/end"), _) => self.0.clear(),
            _ => {}
        }
    }

    pub(super) fn waiting(&self) -> Option<String> {
        self.0.values().next().cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_separates_waiting_questions_from_background_calls_and_quota() {
        let mut stream = Stream::default();
        let lines = [
            json!({"type":"session_meta","payload":{"id":"abc","cwd":"C:\\Code\\River","originator":"Codex Desktop"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"T"}}),
            json!({"type":"event_msg","payload":{"type":"user_message","message":"private message"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"question"}}),
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"other"}}),
            json!({"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"window_minutes":300,"used_percent":42.0}}}}),
        ];
        for (n, line) in lines.iter().enumerate() {
            stream.apply(Source::Codex, "", line, 100 + n as i64);
        }
        let row = stream.row.as_ref().unwrap();
        assert_eq!(row.title(), "River");
        assert_eq!(row.phase, Phase::Waiting);
        assert_eq!(row.host, Host::Desktop);
        assert_eq!(stream.limits[0].used, 42.0);
        stream.apply(
            Source::Codex,
            "",
            &json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"question"}}),
            110,
        );
        assert_eq!(stream.row.as_ref().unwrap().phase, Phase::Running);
        stream.apply(
            Source::Codex,
            "",
            &json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"T"}}),
            111,
        );
        assert_eq!(stream.row.unwrap().phase, Phase::Done);
    }

    #[test]
    fn claude_titles_and_question_results_preserve_the_user_turn() {
        let mut s = Stream::default();
        for (n, v) in [
            json!({"type":"custom-title","customTitle":"Named"}),
            json!({"type":"ai-title","aiTitle":"Other"}),
            json!({"type":"user","uuid":"U","message":{"content":"a private prompt"}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","name":"AskUserQuestion"}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"Finished."}]}}),
        ]
        .iter()
        .enumerate()
        {
            s.apply(Source::Claude, "id", v, n as i64 + 1000);
            if n == 3 {
                assert_eq!(s.row.as_ref().unwrap().phase, Phase::Waiting);
            }
        }
        let row = s.row.unwrap();
        assert_eq!((&*row.title, &*row.turn, row.phase), ("Named", "U", Phase::Done));
    }

    #[test]
    fn dsh_paired_events_clear_only_the_matching_wait() {
        let mut p = DshPending::default();
        p.apply(&json!({"type":"approval/asked","data":{"id":"1","toolName":"Read"}}));
        p.apply(&json!({"type":"approval/decided","data":{"id":"2"}}));
        assert_eq!(p.waiting().as_deref(), Some("Read"));
        p.apply(&json!({"type":"turn/end"}));
        assert_eq!(p.waiting(), None);
    }
}
