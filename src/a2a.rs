//! A2A (Agent2Agent) v1.0 client adapter.
//!
//! The corner: Microsoft's declarative orchestration format driving Google's
//! agent wire protocol. An lfw `InvokeAgent` whose agent YAML declares
//! `connection: {kind: a2a, endpoint: <base url>}` is invoked over A2A:
//!
//! 1. Discovery: `GET <base>/.well-known/agent.json` → Agent Card
//!    (name, skills; the card is the capability advertisement).
//! 2. Send: `POST <card url>` JSON-RPC 2.0 `message/send` with text parts.
//! 3. Poll: `tasks/get` until the task reaches a terminal state
//!    (`completed` | `failed` | `canceled`).
//! 4. Artifacts/parts are collected into the agent response.
//!
//! Spec: a2a-protocol.org v1.0 (March 2026; v1.0.1 May 2026), Linux
//! Foundation Agentic AI Foundation. Parsing is tolerant — unknown fields
//! are ignored, missing pieces degrade to `Unknown`, never to a panic.
//!
//! Auth: `A2A_BEARER` env supplies a bearer token when the server needs one;
//! fail-closed without it (the server's 401 becomes a `Disproven` step with
//! the status as evidence, per the nvidia-nim skill rule: a 401/403 is a
//! question about the request first).

use crate::agent::{AgentAdapter, AgentError, AgentRequest, AgentResponse};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const TERMINAL: &[&str] = &["completed", "failed", "canceled"];

pub struct A2aAdapter {
    pub poll_interval: Duration,
    pub timeout: Duration,
}

impl Default for A2aAdapter {
    fn default() -> Self {
        A2aAdapter {
            poll_interval: Duration::from_millis(500),
            timeout: Duration::from_secs(300),
        }
    }
}

impl A2aAdapter {
    fn bearer() -> Option<String> {
        std::env::var("A2A_BEARER").ok().filter(|s| !s.is_empty())
    }

    fn post(&self, url: &str, body: &Value) -> Result<Value, AgentError> {
        let mut req = ureq::post(url).set("Content-Type", "application/json");
        if let Some(tok) = Self::bearer() {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        let resp = req
            .timeout(self.timeout)
            .send_string(&body.to_string())
            .map_err(|e| AgentError {
                kind: "network",
                message: format!("POST {url}: {e}"),
            })?;
        let status = resp.status();
        let text = resp.into_string().map_err(|e| AgentError {
            kind: "protocol",
            message: format!("read body: {e}"),
        })?;
        if status == 401 || status == 403 {
            return Err(AgentError {
                kind: "auth",
                message: format!("A2A server rejected credentials (HTTP {status})"),
            });
        }
        if status < 200 || status >= 300 {
            return Err(AgentError {
                kind: "protocol",
                message: format!("A2A server HTTP {status}: {}", text.chars().take(200).collect::<String>()),
            });
        }
        serde_json::from_str(&text).map_err(|e| AgentError {
            kind: "protocol",
            message: format!("bad JSON-RPC envelope: {e}"),
        })
    }

    fn rpc(&self, url: &str, method: &str, params: Value) -> Result<Value, AgentError> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let env = self.post(url, &body)?;
        if let Some(err) = env.get("error") {
            return Err(AgentError {
                kind: "provider",
                message: format!("JSON-RPC error: {}", err.to_string().chars().take(300).collect::<String>()),
            });
        }
        Ok(env.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Fetch and minimally validate the Agent Card.
    pub fn fetch_card(&self, base: &str) -> Result<A2aCard, AgentError> {
        let url = format!("{}/.well-known/agent.json", base.trim_end_matches('/'));
        let mut req = ureq::get(&url);
        if let Some(tok) = Self::bearer() {
            req = req.set("Authorization", &format!("Bearer {tok}"));
        }
        let text = req
            .timeout(self.timeout)
            .call()
            .map_err(|e| AgentError {
                kind: "network",
                message: format!("GET {url}: {e}"),
            })?
            .into_string()
            .map_err(|e| AgentError {
                kind: "protocol",
                message: format!("read card: {e}"),
            })?;
        let v: Value = serde_json::from_str(&text).map_err(|e| AgentError {
            kind: "protocol",
            message: format!("bad agent card JSON: {e}"),
        })?;
        let name = v.get("name").and_then(|n| n.as_str()).unwrap_or("?").to_string();
        let endpoint = v
            .get("url")
            .and_then(|u| u.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| base.to_string());
        let skills: Vec<String> = v
            .get("skills")
            .and_then(|s| s.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|sk| {
                        sk.get("id").and_then(|i| i.as_str())
                            .or_else(|| sk.get("name").and_then(|i| i.as_str()))
                            .map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(A2aCard { name, endpoint, skills, raw: v })
    }

    fn task_state(task: &Value) -> String {
        task.get("status")
            .and_then(|s| s.get("state"))
            .and_then(|s| s.as_str())
            .unwrap_or("unknown")
            .to_string()
    }

    fn task_text(task: &Value) -> String {
        let mut out = Vec::new();
        if let Some(arts) = task.get("artifacts").and_then(|a| a.as_array()) {
            for art in arts {
                if let Some(parts) = art.get("parts").and_then(|p| p.as_array()) {
                    for p in parts {
                        if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                            out.push(t.to_string());
                        }
                    }
                }
            }
        }
        // Some servers put the reply in status.message.parts instead.
        if out.is_empty() {
            if let Some(parts) = task
                .get("status").and_then(|s| s.get("message"))
                .and_then(|m| m.get("parts")).and_then(|p| p.as_array())
            {
                for p in parts {
                    if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                        out.push(t.to_string());
                    }
                }
            }
        }
        out.join("\n")
    }
}

#[derive(Debug, Clone)]
pub struct A2aCard {
    pub name: String,
    pub endpoint: String,
    pub skills: Vec<String>,
    pub raw: Value,
}

impl AgentAdapter for A2aAdapter {
    fn name(&self) -> &'static str {
        "a2a"
    }

    fn invoke(&self, req: &AgentRequest) -> Result<AgentResponse, AgentError> {
        let start = Instant::now();
        // The base URL travels in model_id: exec puts the connection endpoint
        // there for kind=a2a agents ("a2a::<url>" or bare URL).
        let base = req
            .model_id
            .strip_prefix("a2a::")
            .unwrap_or(&req.model_id)
            .trim();
        if base.is_empty() {
            return Err(AgentError {
                kind: "config",
                message: "a2a agent needs connection.endpoint as the base URL".into(),
            });
        }
        let card = self.fetch_card(base)?;
        let message_id = format!("lfw-{}", &crate::receipt::sha256_hex(&format!("{}{:?}", req.agent_name, start))[..12]);
        let params = json!({
            "message": {
                "role": "user",
                "messageId": message_id,
                "parts": [{"kind": "text", "text": format!("{}\n\n{}", req.instructions, req.input_text)}],
            },
        });
        let task = self.rpc(&card.endpoint, "message/send", params)?;
        let task_id = task.get("id").and_then(|i| i.as_str()).ok_or(AgentError {
            kind: "protocol",
            message: "message/send returned no task id".into(),
        })?.to_string();

        let deadline = Instant::now() + self.timeout;
        let final_task = loop {
            if Instant::now() > deadline {
                let _ = self.rpc(&card.endpoint, "tasks/cancel", json!({"id": task_id}));
                return Err(AgentError {
                    kind: "timeout",
                    message: format!("task {task_id} did not finish in {:?}", self.timeout),
                });
            }
            let t = self.rpc(&card.endpoint, "tasks/get", json!({"id": task_id}))?;
            let state = Self::task_state(&t);
            if TERMINAL.contains(&state.as_str()) {
                break t;
            }
            std::thread::sleep(self.poll_interval);
        };

        let state = Self::task_state(&final_task);
        let text = Self::task_text(&final_task);
        let parsed = if text.trim_start().starts_with('{') {
            serde_json::from_str::<Value>(&text).unwrap_or_else(|_| json!({"text": text}))
        } else {
            json!({"text": text})
        };
        if state == "failed" || state == "canceled" {
            return Err(AgentError {
                kind: "provider",
                message: format!("A2A task {task_id} ended {state}: {}", text.chars().take(300).collect::<String>()),
            });
        }
        Ok(AgentResponse {
            text: text.clone(),
            parsed,
            model: format!("a2a/{}/{}", card.name, card.skills.first().cloned().unwrap_or_default()),
            latency_ms: start.elapsed().as_millis(),
        })
    }
}
