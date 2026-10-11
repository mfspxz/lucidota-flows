//! eventd outbox integration — events, never timers.
//!
//! The engine appends newline-JSON to `~/workspace/eventd/state/events.jsonl`
//! (same outbox the daemon's watches write). The `eventd-alerts` hook wakes an
//! agent only on actionable kinds. The engine itself never polls.

use chrono::Utc;
use serde_json::{json, Value};
use std::fs::OpenOptions;
use std::io::Write;

pub fn outbox_path() -> String {
    shellexpand_home("~/workspace/eventd/state/events.jsonl")
}

fn shellexpand_home(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return format!("{home}/{rest}");
        }
    }
    p.to_string()
}

/// Append one event to the outbox. Best-effort: a missing outbox directory
/// must not fail a workflow run (the receipts are the durable record).
pub fn emit(kind: &str, fields: Value) {
    let mut obj = match fields {
        Value::Object(m) => m,
        other => {
            let mut m = serde_json::Map::new();
            m.insert("data".into(), other);
            m
        }
    };
    obj.insert("kind".into(), Value::String(format!("workflow.{kind}")));
    obj.insert(
        "ts".into(),
        Value::String(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    );
    obj.insert("source".into(), Value::String("lfw".into()));
    let line = serde_json::to_string(&Value::Object(obj)).unwrap_or_default();
    if line.is_empty() {
        return;
    }
    let path = outbox_path();
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "{line}");
    }
}

pub fn started(workflow_id: &str, run_id: &str, artifact_hash: &str) {
    emit("started", json!({
        "workflow_id": workflow_id, "run_id": run_id,
        "artifact_hash": artifact_hash,
    }));
}

pub fn action_claimed(run_id: &str, action_id: &str, action_kind: &str) {
    emit("action.claimed", json!({
        "run_id": run_id, "action_id": action_id, "action_kind": action_kind,
    }));
}

pub fn action_established(
    run_id: &str,
    action_id: &str,
    verdict: &str,
    seal: &str,
) {
    emit("action.established", json!({
        "run_id": run_id, "action_id": action_id,
        "verdict": verdict, "receipt_seal": seal,
    }));
}

pub fn checkpoint_requested(run_id: &str, checkpoint_id: &str, prompt: &str) {
    emit("checkpoint.requested", json!({
        "run_id": run_id, "checkpoint_id": checkpoint_id, "prompt": prompt,
    }));
}

pub fn completed(run_id: &str, verdict: &str, steps_executed: usize) {
    emit("completed", json!({
        "run_id": run_id, "verdict": verdict, "steps_executed": steps_executed,
    }));
}
