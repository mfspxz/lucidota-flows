//! Stripe merchant adapter — the commerce corner.
//!
//! An lfw `InvokeAgent` whose agent YAML sets `model.id: stripe::<tool>`
//! executes a Stripe MCP tool via the sanctioned `stripe` CLI:
//! `stripe call-tool --name <tool> --arguments-json '<json>'`.
//!
//! The tool name and argument shape come from the connected account's live
//! tool catalogue (`stripe list-tools`) — never hardcoded, never guessed.
//! The workflow builds the arguments JSON with the expression language
//! (object literals), e.g. `={amount: Local.Invoice.total, currency: "cad"}`.
//!
//! Fail-closed: when the connector isn't linked, the step goes `Disproven`
//! with the reconnect remedy as evidence — the workflow tells the operator
//! exactly what to do instead of dying obscurely. Writes are never retried
//! automatically: a failed or timed-out write may have completed side-effect.

use crate::agent::{AgentAdapter, AgentError, AgentRequest, AgentResponse};
use serde_json::{json, Value};
use std::process::Command;
use std::time::Instant;

pub struct StripeAdapter {
    pub stripe_bin: String,
    pub timeout_secs: u64,
}

impl Default for StripeAdapter {
    fn default() -> Self {
        StripeAdapter {
            stripe_bin: "stripe".into(),
            timeout_secs: 120,
        }
    }
}

impl AgentAdapter for StripeAdapter {
    fn name(&self) -> &'static str {
        "stripe"
    }

    fn invoke(&self, req: &AgentRequest) -> Result<AgentResponse, AgentError> {
        let start = Instant::now();
        let tool = req.model_id.strip_prefix("stripe::").unwrap_or("").trim();
        if tool.is_empty() {
            return Err(AgentError {
                kind: "config",
                message: "stripe agent needs model.id = stripe::<tool>".into(),
            });
        }
        // Arguments must be a JSON object; the workflow builds it.
        let args: Value = serde_json::from_str(req.input_text.trim()).map_err(|_| AgentError {
            kind: "config",
            message: format!(
                "stripe tool '{tool}' needs a JSON object as input; got: {}",
                req.input_text.chars().take(120).collect::<String>()
            ),
        })?;
        if !args.is_object() {
            return Err(AgentError {
                kind: "config",
                message: "stripe tool arguments must be a JSON object".into(),
            });
        }

        let out = Command::new(&self.stripe_bin)
            .arg("call-tool")
            .arg("--name")
            .arg(tool)
            .arg("--arguments-json")
            .arg(args.to_string())
            .output()
            .map_err(|e| AgentError {
                kind: "spawn",
                message: format!("stripe CLI: {e}"),
            })?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();

        if !out.status.success() {
            // Fail-closed with the remedy as evidence.
            if stderr.contains("not_connected") || stderr.contains("reconnect required") {
                return Err(AgentError {
                    kind: "auth",
                    message: "Stripe merchant not connected. Remedy: run `stripe authorize-url` and complete OAuth, then re-run.".into(),
                });
            }
            return Err(AgentError {
                kind: "provider",
                message: format!(
                    "stripe call-tool '{tool}' failed: {}",
                    format!("{stderr} {stdout}").chars().take(400).collect::<String>()
                ),
            });
        }
        // Never retry: per the skill, a failed/timed-out write may have completed.
        let parsed: Value =
            serde_json::from_str(&stdout).unwrap_or_else(|_| json!({"raw": stdout}));
        let text = parsed
            .get("url")
            .and_then(|u| u.as_str())
            .map(|u| format!("payment link: {u}"))
            .unwrap_or_else(|| {
                serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| stdout.clone())
            });
        Ok(AgentResponse {
            text: text.clone(),
            parsed,
            model: format!("stripe/{tool}"),
            latency_ms: start.elapsed().as_millis(),
        })
    }
}
