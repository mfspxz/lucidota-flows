//! Agent adapters: how an `InvokeAgent` action gets its response.
//!
//! Provider routing doctrine (standing): generation goes through providers,
//! Muse orchestrates. `RouterAdapter` calls Zackary's ai-router worker
//! (OpenAI-compatible) via the sanctioned `router-call.py` — authd surrogate,
//! never raw keys. `StubAdapter` is the deterministic stand-in for tests and
//! offline runs. Every invocation records model + latency + output size in
//! the receipt payload (model behavior is a measured metric).

use serde_json::{json, Value};
use std::collections::HashMap;
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct AgentRequest {
    pub agent_name: String,
    pub instructions: String,
    pub input_text: String,
    pub output_schema: Option<Value>,
    pub model_id: String,
}

#[derive(Debug, Clone)]
pub struct AgentResponse {
    /// Raw text from the provider.
    pub text: String,
    /// Parsed JSON when the output looks like JSON, else `{"text": ...}`.
    pub parsed: Value,
    pub model: String,
    pub latency_ms: u128,
}

#[derive(Debug, Clone)]
pub struct AgentError {
    pub kind: &'static str,
    pub message: String,
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.kind, self.message)
    }
}

pub trait AgentAdapter {
    fn name(&self) -> &'static str;
    fn invoke(&self, req: &AgentRequest) -> Result<AgentResponse, AgentError>;
}

fn parse_output(text: &str) -> Value {
    let t = text.trim();
    if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            return v;
        }
    }
    json!({"text": text})
}

// ---------------------------------------------------------------------------
// Deterministic stub — tests, offline runs, schema validation.
// ---------------------------------------------------------------------------

pub struct StubAdapter {
    canned: HashMap<String, String>,
    pub fallback_echo: bool,
}

impl StubAdapter {
    pub fn new(canned: HashMap<String, String>) -> Self {
        StubAdapter { canned, fallback_echo: true }
    }
}

impl AgentAdapter for StubAdapter {
    fn name(&self) -> &'static str { "stub" }

    fn invoke(&self, req: &AgentRequest) -> Result<AgentResponse, AgentError> {
        let start = Instant::now();
        let text = match self.canned.get(&req.agent_name) {
            Some(t) => t.clone(),
            None if self.fallback_echo => format!(
                "[stub:{}] instructions-hash={} input={}",
                req.agent_name,
                crate::receipt::sha256_hex(&req.instructions)[..12].to_string(),
                req.input_text.chars().take(200).collect::<String>(),
            ),
            None => {
                return Err(AgentError {
                    kind: "unknown_agent",
                    message: format!("no canned response for '{}'", req.agent_name),
                })
            }
        };
        Ok(AgentResponse {
            parsed: parse_output(&text),
            text,
            model: "stub/v1".into(),
            latency_ms: start.elapsed().as_millis(),
        })
    }
}

// ---------------------------------------------------------------------------
// ai-router adapter — OpenAI-compatible chat completions via router-call.py.
// ---------------------------------------------------------------------------

pub struct RouterAdapter {
    pub router_bin: String,
    pub default_model: String,
    pub timeout_secs: u64,
}

impl RouterAdapter {
    pub fn from_env() -> Self {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/home/hatch".into());
        RouterAdapter {
            router_bin: std::env::var("LFW_ROUTER_BIN").unwrap_or_else(|_| {
                format!("{home}/workspace/skills/ai-router/bin/router-call.py")
            }),
            // Standing order: DeepSeek is the money — route generation there first.
            default_model: std::env::var("LFW_MODEL").unwrap_or_else(|_| "deepseek-chat".into()),
            timeout_secs: 120,
        }
    }
}

impl AgentAdapter for RouterAdapter {
    fn name(&self) -> &'static str { "ai-router" }

    fn invoke(&self, req: &AgentRequest) -> Result<AgentResponse, AgentError> {
        let start = Instant::now();
        let model = if req.model_id.is_empty() { self.default_model.clone() } else { req.model_id.clone() };
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": req.instructions},
                {"role": "user", "content": req.input_text},
            ],
            "temperature": 0.3,
        });
        let body_path = std::env::temp_dir().join(format!("lfw-req-{}.json", std::process::id()));
        std::fs::write(&body_path, serde_json::to_string(&body).unwrap())
            .map_err(|e| AgentError { kind: "io", message: e.to_string() })?;

        let out = Command::new("python3")
            .arg(&self.router_bin)
            .arg("POST")
            .arg("/v1/chat/completions")
            .arg("--data")
            .arg(format!("@{}", body_path.display()))
            .arg("--full")
            .output()
            .map_err(|e| AgentError { kind: "spawn", message: e.to_string() })?;
        let _ = std::fs::remove_file(&body_path);

        if !out.status.success() {
            return Err(AgentError {
                kind: "router",
                message: format!("router-call exited {}: {}", out.status,
                    String::from_utf8_lossy(&out.stderr).chars().take(300).collect::<String>()),
            });
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        // router-call.py prints status then body; body starts at first '{'.
        let json_start = stdout.find('{').ok_or(AgentError {
            kind: "protocol",
            message: format!("no JSON body in router output: {}", stdout.chars().take(200).collect::<String>()),
        })?;
        let resp: Value = serde_json::from_str(&stdout[json_start..]).map_err(|e| AgentError {
            kind: "protocol",
            message: format!("bad router JSON: {e}"),
        })?;
        if let Some(err) = resp.get("error") {
            return Err(AgentError { kind: "provider", message: err.to_string().chars().take(300).collect() });
        }
        let text = resp
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let used_model = resp.pointer("/model").and_then(|v| v.as_str()).unwrap_or(&model).to_string();
        Ok(AgentResponse {
            parsed: parse_output(&text),
            text,
            model: used_model,
            latency_ms: start.elapsed().as_millis(),
        })
    }
}
