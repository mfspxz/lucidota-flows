//! Deterministic workflow executor.
//!
//! Semantics (verified against `microsoft/agent-framework` samples):
//! - `trigger.actions` is the top-level action list; `GotoAction` jumps by
//!   action `id` within that list (samples jump out of nested
//!   `ConditionGroup`s to a top-level `EndWorkflow`).
//! - `ConditionGroup` evaluates conditions in order; the first true branch
//!   runs. A false condition is *not* a failure — trinary honesty.
//! - Every action seals a `claimed` receipt when it fires and an
//!   `established` receipt when its terminal observation lands.
//!   A failed agent step is `established` (the *observation* is vouched for);
//!   the failure lives in the payload and the step verdict is `Disproven`.
//! - Loop guard: `max_steps` bounds total action executions; exceeding it
//!   halts the run as `Disproven` (liveness evidence, not a hang).

use crate::agent::{AgentAdapter, AgentRequest};
use crate::events;
use crate::expr::{self, Scopes};
use crate::ontology::Verdict;
use crate::receipt::{Chain, ReceiptStatus};
use crate::schema::*;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointPolicy {
    /// Non-interactive: approve everything (pipelines, tests).
    AutoApprove,
    /// Ask on stdin (human authority at the terminal).
    AskStdin,
    /// Deny everything (dry-run of the gate).
    Deny,
}

pub struct RunConfig<'a> {
    pub workflow_id: String,
    pub run_id: String,
    pub actor: String,
    pub conversation_id: String,
    pub input: Value,
    pub agents: HashMap<String, AgentDoc>,
    pub adapter: &'a dyn AgentAdapter,
    pub checkpoint: CheckpointPolicy,
    pub max_steps: usize,
    pub receipts_dir: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StepRecord {
    pub action_id: String,
    pub action_kind: String,
    pub executed: bool,
    pub verdict: Verdict,
    pub seal: String,
    pub note: String,
}

#[derive(Debug)]
pub struct RunReport {
    pub run_id: String,
    pub workflow_id: String,
    pub verdict: Verdict,
    pub steps: Vec<StepRecord>,
    pub activities: Vec<String>,
    pub receipts_path: Option<String>,
}

enum Flow {
    Continue,
    Goto(String),
    End,
}

pub struct Executor<'a> {
    cfg: RunConfig<'a>,
    local: Value,
    system: Value,
    env: HashMap<String, String>,
    chain: Chain,
    steps: Vec<StepRecord>,
    activities: Vec<String>,
    executed_count: usize,
    receipts_path: Option<String>,
}

impl<'a> Executor<'a> {
    pub fn new(cfg: RunConfig<'a>) -> Self {
        let system = json!({"ConversationId": cfg.conversation_id});
        let env: HashMap<String, String> = std::env::vars().collect();
        let mut local = json!({});
        if let Value::Object(map) = &cfg.input {
            for (k, v) in map {
                local[k] = v.clone();
            }
        }
        let receipts_path = cfg.receipts_dir.as_ref().map(|d| {
            let p = format!("{}/{}/receipts.jsonl", d, cfg.run_id);
            if let Some(parent) = std::path::Path::new(&p).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            p
        });
        let chain = Chain::new(&cfg.actor.clone());
        Executor { cfg, local, system, env, chain, steps: vec![], activities: vec![],
                   executed_count: 0, receipts_path }
    }

    fn scopes(&self) -> Scopes<'_> {
        Scopes::root(&self.local, &self.system, &self.env)
    }

    fn persist(&self, seal: &crate::receipt::Envelope) {
        if let Some(path) = &self.receipts_path {
            let line = serde_json::to_string(&seal.to_value()).unwrap_or_default();
            if !line.is_empty() {
                use std::fs::OpenOptions;
                use std::io::Write;
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
    }

    fn seal_claimed(&mut self, action_id: &str, kind: &str) {
        let e = self.chain.seal(
            &format!("{}/{}", self.cfg.run_id, action_id),
            ReceiptStatus::Claimed,
            json!({"run_id": self.cfg.run_id, "action_id": action_id, "action_kind": kind}),
        ).expect("seal claimed").clone();
        self.persist(&e);
        events::action_claimed(&self.cfg.run_id, action_id, kind);
    }

    /// Seal the terminal observation. Returns the seal hex.
    fn seal_established(&mut self, action_id: &str, kind: &str, verdict: Verdict,
                        outcome_ok: Option<bool>, detail: Value) -> String {
        let e = self.chain.seal(
            &format!("{}/{}", self.cfg.run_id, action_id),
            ReceiptStatus::Established,
            json!({
                "run_id": self.cfg.run_id,
                "action_id": action_id,
                "action_kind": kind,
                "verdict": verdict.as_str(),
                "outcome_ok": outcome_ok,
                "detail": detail,
            }),
        ).expect("seal established").clone();
        let seal = e.seal.clone();
        self.persist(&e);
        events::action_established(&self.cfg.run_id, action_id, verdict.as_str(), &seal);
        seal
    }

    fn record(&mut self, action_id: &str, kind: &str, executed: bool,
              verdict: Verdict, seal: &str, note: &str) {
        self.steps.push(StepRecord {
            action_id: action_id.into(), action_kind: kind.into(),
            executed, verdict, seal: seal.into(), note: note.into(),
        });
    }

    pub fn run(mut self, actions: &[Action]) -> Result<RunReport, String> {
        events::started(&self.cfg.workflow_id, &self.cfg.run_id,
                        &crate::receipt::sha256_hex("workflow-doc"));
        // index top-level action ids for GotoAction
        let mut index: HashMap<String, usize> = HashMap::new();
        for (i, a) in actions.iter().enumerate() {
            index.entry(a.id().to_string()).or_insert(i);
        }
        let mut pc: usize = 0;
        let mut flow = Flow::Continue;
        while pc < actions.len() {
            if self.executed_count >= self.cfg.max_steps {
                self.halt_loop_guard();
                break;
            }
            let action = &actions[pc];
            match self.run_action(action)? {
                Flow::Continue => pc += 1,
                Flow::End => break,
                Flow::Goto(target) => {
                    match index.get(&target) {
                        Some(&pos) => pc = pos,
                        None => {
                            self.record(&target, "GotoAction", true, Verdict::Disproven, "",
                                &format!("goto target '{target}' not found"));
                            return Err(format!("goto target '{target}' not found"));
                        }
                    }
                    flow = Flow::Continue;
                }
            }
            let _ = &flow;
        }
        let verdict = Verdict::fold(self.steps.iter().map(|s| (s.executed, &s.verdict)));
        events::completed(&self.cfg.run_id, verdict.as_str(), self.executed_count);
        // Verify our own chain before reporting — a broken chain is Disproven.
        let chain_ok = self.chain.verify_chain().is_ok();
        let verdict = if chain_ok { verdict } else { Verdict::Disproven };
        Ok(RunReport {
            run_id: self.cfg.run_id.clone(),
            workflow_id: self.cfg.workflow_id.clone(),
            verdict,
            steps: self.steps,
            activities: self.activities,
            receipts_path: self.receipts_path.clone(),
        })
    }

    fn halt_loop_guard(&mut self) {
        let seal = self.seal_established(
            "<loop-guard>", "LoopGuard", Verdict::Disproven, Some(false),
            json!({"max_steps": self.cfg.max_steps,
                   "note": "action budget exceeded; run halted, not hung"}),
        );
        self.record("<loop-guard>", "LoopGuard", true, Verdict::Disproven, &seal,
                    "max_steps exceeded");
    }

    fn guard(&mut self) -> Result<(), String> {
        self.executed_count += 1;
        if self.executed_count > self.cfg.max_steps {
            return Err("max_steps exceeded inside nested actions".into());
        }
        Ok(())
    }

    fn run_action(&mut self, action: &Action) -> Result<Flow, String> {
        self.guard()?;
        let kind = action_kind(action);
        let id = action.id().to_string();
        self.seal_claimed(&id, kind);
        let (flow, verdict, outcome_ok, note, detail) = match action {
            Action::InvokeAzureAgent(a) | Action::InvokeAgent(a) => self.do_invoke(a),
            Action::ConditionGroup(g) => self.do_conditions(g),
            Action::GotoAction(g) => Ok((Flow::Goto(g.action_id.clone()), Verdict::Proven,
                Some(true), format!("goto {}", g.action_id), json!({}))),
            Action::SetVariable(s) => self.do_setvar(s),
            Action::SendActivity(s) => self.do_activity(s),
            Action::CreateConversation(c) => self.do_create_conversation(c),
            Action::EndWorkflow(_) => Ok((Flow::End, Verdict::Proven, Some(true),
                "end".into(), json!({}))),
            Action::EndConversation(_) => Ok((Flow::End, Verdict::Proven, Some(true),
                "conversation ended".into(), json!({}))),
            Action::ResetVariable(r) => {
                expr::set_path(&mut self.local, &r.variable, Value::Null);
                Ok((Flow::Continue, Verdict::Proven, Some(true),
                    format!("{} cleared", r.variable),
                    json!({"variable": r.variable, "cleared": true})))
            }
            Action::SetTextVariable(s) => {
                // Literal text template: interpolate, don't expression-eval.
                // (Non-string YAML values land literally via the same helper.)
                let val = expr::yaml_value(&s.value, &self.scopes())
                    .unwrap_or(Value::Null);
                let chars = match &val {
                    Value::String(t) => t.len(),
                    _ => 0,
                };
                expr::set_path(&mut self.local, &s.variable, val);
                Ok((Flow::Continue, Verdict::Proven, Some(true),
                    format!("{} set (text)", s.variable),
                    json!({"variable": s.variable, "chars": chars})))
            }
            Action::HumanCheckpoint(h) => self.do_checkpoint(h),
            Action::Unknown => Ok((Flow::Continue, Verdict::Unknown, None,
                "unknown action kind; skipped, no vote".into(), json!({}))),
        }?;
        let seal = self.seal_established(&id, kind, verdict, outcome_ok, detail);
        self.record(&id, kind, true, verdict, &seal, &note);
        Ok(flow)
    }

    /// Nested action lists (inside ConditionGroup branches). A Goto inside a
    /// nested list propagates up to the top-level dispatcher.
    fn run_nested(&mut self, actions: &[Action]) -> Result<Flow, String> {
        for action in actions {
            match self.run_action(action)? {
                Flow::Continue => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Continue)
    }

    fn do_invoke(&mut self, a: &InvokeAgent) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        // Agent names may be expressions (DeepResearch: name: =First(Local.NextSpeaker).name).
        let agent_name = if a.agent.name.starts_with('=') {
            expr::val_to_string(
                &expr::eval_expr(&a.agent.name, &self.scopes()).unwrap_or(Value::Null),
            )
        } else {
            a.agent.name.clone()
        };
        let agent_doc = match self.cfg.agents.get(&agent_name) {
            Some(d) => d.clone(),
            None => {
                let note = format!("agent '{agent_name}' not defined");
                return Ok((Flow::Continue, Verdict::Disproven, Some(false), note.clone(),
                    json!({"error": note})));
            }
        };
        // Build the input text: explicit messages template wins, else arguments.
        let input_text = if let Some(m) = &a.input.messages {
            expr::interpolate(m, &self.scopes()).unwrap_or_else(|e| format!("<expr error: {e}>"))
        } else if !a.input.arguments.is_empty() {
            let mut parts = Vec::new();
            for (k, v) in &a.input.arguments {
                let val = expr::interpolate(v, &self.scopes())
                    .unwrap_or_else(|e| format!("<expr error: {e}>"));
                parts.push(format!("{k}: {val}"));
            }
            parts.join("\n")
        } else {
            String::new()
        };
        // externalLoop: evaluate `when`; a false `when` skips invocation —
        // not an error, a policy decision (Unknown, no vote).
        if let Some(el) = &a.input.external_loop {
            match expr::eval_condition(&el.when, &self.scopes()) {
                Ok(false) => {
                    return Ok((Flow::Continue, Verdict::Unknown, None,
                        "externalLoop.when false; invocation skipped".into(),
                        json!({"skipped": true})));
                }
                Ok(true) => {}
                Err(e) => {
                    return Ok((Flow::Continue, Verdict::Disproven, Some(false),
                        format!("externalLoop.when eval error: {e}"),
                        json!({"error": e})));
                }
            }
        }
        let req = AgentRequest {
            agent_name: agent_name.clone(),
            instructions: agent_doc.instructions.clone(),
            input_text,
            output_schema: agent_doc.output_schema.clone(),
            model_id: {
                // Connection kind routes the adapter: `a2a` agents go over the
                // A2A wire protocol; everything else uses the configured adapter.
                // Endpoint templates (=Env.X) are evaluated — BOUNDARY crossing.
                let (id, conn) = match &agent_doc.model {
                    Some(m) => (m.id.clone(), m.connection.clone()),
                    None => (String::new(), None),
                };
                match conn {
                    Some(c) if c.kind == "a2a" => {
                        let ep = if c.endpoint.starts_with('=') {
                            expr::val_to_string(
                                &expr::eval_expr(&c.endpoint, &self.scopes()).unwrap_or(Value::Null),
                            )
                        } else {
                            c.endpoint.clone()
                        };
                        format!("a2a::{ep}")
                    }
                    _ => id,
                }
            },
        };
        // BOUNDARY: crossing to a provider is a verification event — the
        // receipt below carries model id + latency as the evidence.
        let a2a;
        let stripe_ad;
        let adapter: &dyn AgentAdapter = if req.model_id.starts_with("a2a::") {
            a2a = crate::a2a::A2aAdapter::default();
            &a2a
        } else if req.model_id.starts_with("stripe::") {
            stripe_ad = crate::stripe::StripeAdapter::default();
            &stripe_ad
        } else {
            self.cfg.adapter
        };
        match adapter.invoke(&req) {
            Ok(resp) => {
                if let Some(path) = &a.output.response_object {
                    expr::set_path(&mut self.local, path, resp.parsed.clone());
                }
                if let Some(path) = &a.output.messages {
                    expr::set_path(&mut self.local, path, Value::String(resp.text.clone()));
                }
                if a.output.auto_send {
                    self.activities.push(format!("[{agent_name}] {}", resp.text.chars().take(500).collect::<String>()));
                }
                let note = format!("{} responded ({}ms)", resp.model, resp.latency_ms);
                Ok((Flow::Continue, Verdict::Proven, Some(true), note,
                    json!({"model": resp.model, "latency_ms": resp.latency_ms,
                           "output_chars": resp.text.len(),
                           "response_object": a.output.response_object})))
            }
            Err(e) => {
                let note = format!("agent error: {e}");
                Ok((Flow::Continue, Verdict::Disproven, Some(false), note.clone(),
                    json!({"error": note, "kind": e.kind})))
            }
        }
    }

    fn do_conditions(&mut self, g: &ConditionGroup) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        for cond in &g.conditions {
            let val = match expr::eval_condition(&cond.condition, &self.scopes()) {
                Ok(v) => v,
                Err(e) => {
                    return Ok((Flow::Continue, Verdict::Disproven, Some(false),
                        format!("condition '{}' eval error: {e}", cond.id),
                        json!({"condition_id": cond.id, "error": e})));
                }
            };
            if val {
                let flow = self.run_nested(&cond.actions)?;
                let note = format!("branch '{}' taken", cond.id);
                return Ok((flow, Verdict::Proven, Some(true), note,
                    json!({"condition_id": cond.id, "taken": true})));
            }
        }
        Ok((Flow::Continue, Verdict::Proven, Some(true),
            "no branch taken; conditions all false (not a failure)".into(),
            json!({"taken": false})))
    }

    fn do_setvar(&mut self, s: &SetVariable) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        let val = match expr::yaml_value(&s.value, &self.scopes()) {
            Ok(v) => v,
            Err(e) => {
                return Ok((Flow::Continue, Verdict::Disproven, Some(false),
                    format!("value eval error: {e}"), json!({"error": e})));
            }
        };
        expr::set_path(&mut self.local, &s.variable, val.clone());
        Ok((Flow::Continue, Verdict::Proven, Some(true),
            format!("{} set", s.variable), json!({"variable": s.variable, "value": val})))
    }

    fn do_activity(&mut self, s: &SendActivity) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        let text = match &s.activity {
            ActivityText::Text(t) => expr::interpolate(t, &self.scopes())
                .unwrap_or_else(|e| format!("<interpolation error: {e}>")),
            ActivityText::Template(m) => {
                // {Local.Path} shorthand: render the single key as an expression.
                match m.keys().next() {
                    Some(k) => expr::val_to_string(
                        &expr::eval_expr(&format!("={k}"), &self.scopes())
                            .unwrap_or(Value::Null),
                    ),
                    None => String::new(),
                }
            }
        };
        self.activities.push(text.clone());
        Ok((Flow::Continue, Verdict::Proven, Some(true),
            "activity logged".into(), json!({"activity": text})))
    }

    fn do_create_conversation(&mut self, c: &CreateConversation) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        let conv_id = format!("{}-{}", self.cfg.run_id,
            crate::receipt::sha256_hex(&c.id)[..8].to_string());
        expr::set_path(&mut self.local, &c.conversation_id, Value::String(conv_id.clone()));
        Ok((Flow::Continue, Verdict::Proven, Some(true),
            format!("conversation {}", conv_id), json!({"conversation_id": conv_id})))
    }

    fn do_checkpoint(&mut self, h: &HumanCheckpoint) -> Result<(Flow, Verdict, Option<bool>, String, Value), String> {
        // AUTHORITY: the standing right to decide. The engine never approves
        // on its own; the policy decides how the human is consulted.
        let prompt = expr::interpolate(&h.prompt, &self.scopes())
            .unwrap_or_else(|e| format!("<interpolation error: {e}>"));
        events::checkpoint_requested(&self.cfg.run_id, &h.id, &prompt);
        let approved = match self.cfg.checkpoint {
            CheckpointPolicy::AutoApprove => true,
            CheckpointPolicy::Deny => false,
            CheckpointPolicy::AskStdin => {
                eprintln!("[checkpoint:{}] {}", h.id, prompt);
                eprint!("approve? [y/N] ");
                use std::io::Write;
                let _ = std::io::stderr().flush();
                let mut line = String::new();
                std::io::stdin().read_line(&mut line).unwrap_or(0);
                matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
            }
        };
        if let Some(var) = &h.verdict_variable {
            expr::set_path(&mut self.local, var, Value::Bool(approved));
        }
        if approved {
            Ok((Flow::Continue, Verdict::Proven, Some(true),
                "checkpoint approved by authority".into(),
                json!({"approved": true, "policy": format!("{:?}", self.cfg.checkpoint)})))
        } else {
            // Denied: halt the run. The gate disproved the continuation claim.
            Ok((Flow::End, Verdict::Disproven, Some(false),
                "checkpoint DENIED by authority; run halted".into(),
                json!({"approved": false, "policy": format!("{:?}", self.cfg.checkpoint)})))
        }
    }
}

fn action_kind(a: &Action) -> &'static str {
    match a {
        Action::InvokeAzureAgent(_) => "InvokeAzureAgent",
        Action::InvokeAgent(_) => "InvokeAgent",
        Action::ConditionGroup(_) => "ConditionGroup",
        Action::GotoAction(_) => "GotoAction",
        Action::SetVariable(_) => "SetVariable",
        Action::SendActivity(_) => "SendActivity",
        Action::CreateConversation(_) => "CreateConversation",
        Action::EndWorkflow(_) => "EndWorkflow",
        Action::ResetVariable(_) => "ResetVariable",
        Action::SetTextVariable(_) => "SetTextVariable",
        Action::EndConversation(_) => "EndConversation",
        Action::HumanCheckpoint(_) => "HumanCheckpoint",
        Action::Unknown => "Unknown",
    }
}
