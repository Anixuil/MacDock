//! Only a live PermissionRequest (or Claude's AskUserQuestion) owns a reply
//! channel. A similar-looking JSONL event can never create an approval card.
use super::model::{folder, fresh_id, short, Key, Phase, Source};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) const TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const ARM_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Debug)]
pub(super) struct Signal {
    pub key: Key,
    pub phase: Phase,
    pub event: String,
    pub tool: String,
    pub project: String,
    pub pid: Option<u32>,
    pub turn: String,
    pub received: i64,
}

impl Signal {
    pub(super) fn parse(source: Source, event: &str, value: &Value, pid: Option<u32>) -> Option<Self> {
        let id = value["session_id"].as_str()?;
        let phase = match event {
            "SessionStart" | "SessionEnd" => Phase::Idle,
            "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => Phase::Running,
            "PermissionRequest" | "PreToolUse" => Phase::Waiting,
            "Notification" => match value["notification_type"].as_str()? {
                "permission_prompt" | "elicitation_dialog" | "agent_needs_input" => Phase::Waiting,
                _ => return None,
            },
            "Stop" => Phase::Done,
            _ => return None,
        };
        Some(Self {
            key: Key::new(source, id)?,
            phase,
            event: event.to_owned(),
            project: folder(value["cwd"].as_str().unwrap_or("")),
            tool: short(value["tool_name"].as_str().unwrap_or(""), 64),
            turn: short(value["turn_id"].as_str().unwrap_or(""), 100),
            pid,
            received: crate::ai_usage::now(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Question {
    pub text: String,
    pub options: Vec<(String, String)>,
    pub multiple: bool,
}

fn field(v: &Value, max: usize) -> Option<String> {
    let s = v.as_str()?;
    (!s.trim().is_empty() && s.chars().count() <= max && short(s, max) == s).then(|| s.to_owned())
}

fn question(v: &Value) -> Option<Question> {
    let text = field(&v["question"], 512)?;
    let list = v["options"].as_array()?;
    if !(1..=8).contains(&list.len()) {
        return None;
    }
    let mut options = Vec::new();
    for option in list {
        let label = field(&option["label"], 128)?;
        if options.iter().any(|(existing, _)| *existing == label) {
            return None;
        }
        options.push((label, short(option["description"].as_str().unwrap_or(""), 180)));
    }
    Some(Question {
        text,
        options,
        multiple: v["multiSelect"].as_bool().unwrap_or(false),
    })
}

#[derive(Clone, Debug)]
pub(super) enum Kind {
    Permission { details: String },
    Questions(Vec<Question>),
}

impl Kind {
    /// Never approve a truncated command, a malformed question or a raw
    /// transcript. The client still has its normal full-size approval UI.
    pub(super) fn parse(signal: &Signal, value: &Value) -> Option<Self> {
        let input = &value["tool_input"];
        if !input.is_object() || !signal.key.source.approvals() {
            return None;
        }
        match signal.event.as_str() {
            "PermissionRequest" if !signal.tool.is_empty() && signal.tool != "AskUserQuestion" => {
                if field(&value["tool_name"], 64)? != signal.tool {
                    return None;
                }
                let details = serde_json::to_string(input).ok()?;
                if details.len() > 4096 || short(&details, 4096) != details {
                    return None;
                }
                Some(Kind::Permission { details })
            }
            "PreToolUse" if signal.key.source == Source::Claude && signal.tool == "AskUserQuestion" => {
                let raw = input["questions"].as_array()?;
                if !(1..=4).contains(&raw.len()) {
                    return None;
                }
                let mut questions: Vec<Question> = Vec::new();
                for item in raw {
                    let q = question(item)?;
                    if questions.iter().any(|old| old.text == q.text) {
                        return None;
                    }
                    questions.push(q);
                }
                Some(Kind::Questions(questions))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Allow,
    Deny,
    Return,
    Answer(HashMap<String, String>),
}

impl Decision {
    pub(super) fn encode(&self) -> Value {
        match self {
            Self::Allow => json!({"decision":"allow"}),
            Self::Deny => json!({"decision":"deny"}),
            Self::Answer(values) => json!({"answers":values}),
            Self::Return => json!({}),
        }
    }
}

/// Construct a client-native reply only in the child that holds the original
/// request. Other event types cannot be turned into an authorization.
pub(super) fn reply(source: Source, event: &str, input: &Value, decision: &Value) -> Option<Value> {
    if event == "PermissionRequest" && input["tool_name"] != "AskUserQuestion" && source.approvals() {
        let behavior = match decision["decision"].as_str()? {
            "allow" => "allow",
            "deny" => "deny",
            _ => return None,
        };
        return Some(json!({"hookSpecificOutput":{
            "hookEventName":"PermissionRequest",
            "decision":{"behavior":behavior}
        }}));
    }
    if source != Source::Claude || event != "PreToolUse" || input["tool_name"] != "AskUserQuestion" {
        return None;
    }
    let answers = decision["answers"].as_object()?;
    let mut updated = input["tool_input"].clone();
    let questions = updated["questions"].as_array()?;
    if questions.len() != answers.len() || answers.is_empty() {
        return None;
    }
    for q in questions {
        let text = q["question"].as_str()?;
        let answer = answers.get(text)?.as_str()?;
        if answer.trim().is_empty() || answer.len() > 4096 {
            return None;
        }
    }
    updated["answers"] = Value::Object(answers.clone());
    Some(json!({"hookSpecificOutput":{
        "hookEventName":"PreToolUse", "permissionDecision":"allow", "updatedInput":updated
    }}))
}

pub(super) struct Request {
    pub token: u32,
    pub signal: Signal,
    pub kind: Kind,
    pub expires: Instant,
    pub alive: Arc<AtomicBool>,
    pub front: bool,
    tx: SyncSender<Decision>,
    pub submitted: bool,
    pub shown: bool,
    /// A card can be queued, or temporarily obscured by a different page.
    /// Only a currently visible card can be armed.
    pub visible_since: Option<Instant>,
    pub answers: HashMap<usize, Vec<String>>,
}

impl Request {
    pub(super) fn new(signal: Signal, kind: Kind, start: Instant, front: bool) -> (Self, Receiver<Decision>) {
        let (tx, rx) = mpsc::sync_channel(1);
        (
            Self {
                token: fresh_id(),
                signal,
                kind,
                expires: start + TIMEOUT,
                alive: Arc::new(AtomicBool::new(true)),
                front,
                tx,
                submitted: false,
                shown: false,
                visible_since: None,
                answers: HashMap::new(),
            },
            rx,
        )
    }

    pub(super) fn live(&self, now: Instant) -> bool {
        now < self.expires && self.alive.load(Ordering::Acquire) && !self.submitted
    }

    pub(super) fn armed(&self, now: Instant) -> bool {
        self.live(now)
            && self
                .visible_since
                .is_some_and(|start| now.saturating_duration_since(start) >= ARM_DELAY)
    }

    pub(super) fn answer(&self) -> Option<Decision> {
        let Kind::Questions(questions) = &self.kind else {
            return None;
        };
        let mut answers = HashMap::new();
        for (index, question) in questions.iter().enumerate() {
            let selection = self.answers.get(&index)?;
            if selection.is_empty() || (!question.multiple && selection.len() != 1) {
                return None;
            }
            let answer = selection.join(", ");
            if answer.trim().is_empty() || answer.len() > 4096 {
                return None;
            }
            answers.insert(question.text.clone(), answer);
        }
        Some(Decision::Answer(answers))
    }

    pub(super) fn select(&mut self, question: usize, option: usize) {
        let Kind::Questions(questions) = &self.kind else {
            return;
        };
        let Some(q) = questions.get(question) else { return };
        let Some((label, _)) = q.options.get(option) else {
            return;
        };
        let selected = self.answers.entry(question).or_default();
        if q.multiple && selected.contains(label) {
            selected.retain(|s| s != label);
        } else {
            if !q.multiple {
                selected.clear();
            }
            selected.push(label.clone());
        }
    }

    fn send(&mut self, decision: Decision) -> bool {
        if self.submitted {
            return false;
        }
        self.submitted = true;
        self.tx.try_send(decision).is_ok()
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        // If the owner disappears, leave the decision to the requesting tool.
        if !self.submitted {
            self.send(Decision::Return);
        }
    }
}

#[derive(Default)]
pub(super) struct Queue {
    pub pending: VecDeque<Request>,
}

impl Queue {
    pub(super) fn active(&self) -> Option<&Request> {
        self.pending.front()
    }

    pub(super) fn visible(&mut self, open: bool, now: Instant) {
        if let Some(card) = self.pending.front_mut() {
            if open {
                card.visible_since.get_or_insert(now);
            } else {
                card.visible_since = None;
            }
        }
    }

    pub(super) fn close(&mut self, token: u32) {
        self.pending.retain(|r| r.token != token);
    }

    /// Separate hook helpers can finish out of order. A late Stop for turn
    /// A cannot cancel a waiting request for turn B in the same session.
    /// Preserve session-level fallback for clients that provide no turn ID.
    pub(super) fn reconcile(&mut self, signal: &Signal) -> bool {
        if !matches!(signal.event.as_str(), "Stop" | "SessionEnd" | "UserPromptSubmit") {
            return true;
        }
        let mut still_waiting = false;
        self.pending.retain(|card| {
            if card.signal.key != signal.key {
                return true;
            }
            if signal.turn.is_empty() || card.signal.turn.is_empty() {
                return false;
            }
            let same = signal.turn == card.signal.turn;
            let retain = match signal.event.as_str() {
                "Stop" => !same,
                "UserPromptSubmit" => same,
                _ => false,
            };
            still_waiting |= retain;
            retain
        });
        !still_waiting
    }

    pub(super) fn decide(&mut self, token: u32, decision: Decision, now: Instant) -> bool {
        let Some(card) = self.pending.front_mut() else {
            return false;
        };
        if card.token != token || !card.armed(now) {
            return false;
        }
        match (&card.kind, &decision) {
            (_, Decision::Return) | (Kind::Permission { .. }, Decision::Allow | Decision::Deny) => {}
            (Kind::Questions(_), Decision::Answer(_)) if card.answer().as_ref() == Some(&decision) => {}
            _ => return false,
        }
        card.send(decision)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(start: Instant) -> (Request, Receiver<Decision>) {
        let input = json!({"session_id":"test", "tool_name":"Read", "tool_input":{"file_path":"sample"}});
        let signal = Signal::parse(Source::Codex, "PermissionRequest", &input, None).unwrap();
        let kind = Kind::parse(&signal, &input).unwrap();
        Request::new(signal, kind, start, false)
    }

    #[test]
    fn delayed_status_does_not_return_a_newer_request_for_the_same_session() {
        let now = Instant::now();
        let (mut old, old_reply) = sample(now);
        let (mut new, new_reply) = sample(now);
        old.signal.turn = "first".into();
        new.signal.turn = "second".into();
        let mut status = old.signal.clone();
        status.event = "Stop".into();
        let mut queue = Queue::default();
        queue.pending.extend([old, new]);
        assert!(!queue.reconcile(&status));
        assert_eq!(old_reply.try_recv(), Ok(Decision::Return));
        assert_eq!(queue.active().unwrap().signal.turn, "second");
        status.event = "UserPromptSubmit".into();
        status.turn = "second".into();
        assert!(!queue.reconcile(&status));
        assert!(new_reply.try_recv().is_err());
        status.event = "SessionEnd".into();
        assert!(queue.reconcile(&status));
        assert_eq!(new_reply.try_recv(), Ok(Decision::Return));
    }

    #[test]
    fn approvals_require_a_live_visible_armed_card_and_matching_id() {
        let now = Instant::now();
        let (a, rx_a) = sample(now);
        let (b, rx_b) = sample(now);
        let (first, second) = (a.token, b.token);
        let mut queue = Queue::default();
        queue.pending.extend([a, b]);
        assert!(!queue.decide(first, Decision::Allow, now));
        queue.visible(true, now);
        assert!(!queue.decide(first, Decision::Allow, now));
        let later = now + ARM_DELAY;
        assert!(!queue.decide(second, Decision::Allow, later));
        assert!(queue.decide(first, Decision::Deny, later));
        assert_eq!(rx_a.try_recv(), Ok(Decision::Deny));
        assert!(!queue.decide(first, Decision::Allow, later));
        queue.close(first);
        queue.visible(true, later);
        assert!(!queue.decide(first, Decision::Allow, later + ARM_DELAY));
        queue.visible(false, later + ARM_DELAY);
        assert!(!queue.decide(second, Decision::Allow, later + ARM_DELAY));
        queue.visible(true, later + ARM_DELAY);
        assert!(!queue.decide(second, Decision::Allow, now + TIMEOUT));
        drop(queue);
        assert_eq!(rx_b.try_recv(), Ok(Decision::Return));
    }

    #[test]
    fn no_fake_or_truncated_request_can_be_approved() {
        let input =
            json!({"session_id":"test", "tool_name":"Bash", "tool_input":{"command":"x".repeat(9000)}});
        let signal = Signal::parse(Source::Codex, "PermissionRequest", &input, None).unwrap();
        assert!(Kind::parse(&signal, &input).is_none());
        let decision = Decision::Allow.encode();
        assert!(reply(Source::Codex, "Stop", &input, &decision).is_none());
        assert!(reply(Source::Kimi, "PermissionRequest", &input, &decision).is_none());
        assert!(reply(
            Source::Codex,
            "PermissionRequest",
            &input,
            &Decision::Return.encode()
        )
        .is_none());
    }

    #[test]
    fn only_complete_user_selected_claude_answers_are_forwarded() {
        let input = json!({"session_id":"test","tool_name":"AskUserQuestion","tool_input":{
            "questions":[{"question":"Pick options","options":[{"label":"A"},{"label":"B"}],"multiSelect":true}]
        }});
        let signal = Signal::parse(Source::Claude, "PreToolUse", &input, None).unwrap();
        let (mut card, _rx) = Request::new(
            signal.clone(),
            Kind::parse(&signal, &input).unwrap(),
            Instant::now(),
            false,
        );
        assert!(card.answer().is_none());
        card.select(0, 0);
        card.select(0, 1);
        let decision = card.answer().unwrap().encode();
        let result = reply(Source::Claude, "PreToolUse", &input, &decision).unwrap();
        assert_eq!(
            result["hookSpecificOutput"]["updatedInput"]["answers"]["Pick options"],
            "A, B"
        );
        assert!(reply(Source::Codex, "PreToolUse", &input, &decision).is_none());
        assert!(reply(
            Source::Claude,
            "PermissionRequest",
            &input,
            &Decision::Allow.encode()
        )
        .is_none());
    }
}
