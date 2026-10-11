//! `lfw` — Lucidota Flows: Microsoft Agent Framework declarative workflows,
//! executed by a deterministic Rust engine with ontology-grounded receipts.
//!
//! Usage:
//!   lfw validate <workflow.yaml> [--agents-dir DIR]
//!   lfw run <workflow.yaml> [--agents-dir DIR] [--adapter stub|router]
//!       [--input JSON] [--checkpoint auto|ask|deny] [--actor NAME]
//!       [--receipts-dir DIR] [--max-steps N]

mod agent;
mod a2a;
mod events;
mod exec;
mod expr;
mod ontology;
mod receipt;
mod schema;
mod serve;
mod stripe;

use agent::{RouterAdapter, StubAdapter};
use clap::{Parser, Subcommand, ValueEnum};
use exec::{CheckpointPolicy, Executor, RunConfig};
use schema::Action;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Parser)]
#[command(name = "lfw", version, about = "Declarative workflow engine with receipts")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Parse + lint a workflow (the validator the ecosystem doesn't ship yet).
    Validate {
        workflow: String,
        #[arg(long)]
        agents_dir: Option<String>,
    },
    /// Execute a workflow deterministically.
    Run {
        workflow: String,
        #[arg(long)]
        agents_dir: Option<String>,
        #[arg(long, value_enum, default_value = "stub")]
        adapter: Adapter,
        #[arg(long)]
        input: Option<String>,
        #[arg(long, value_enum, default_value = "auto")]
        checkpoint: CheckpointMode,
        #[arg(long, default_value = "lfw/operator")]
        actor: String,
        #[arg(long)]
        receipts_dir: Option<String>,
        #[arg(long, default_value = "10000")]
        max_steps: usize,
        /// Canned stub responses as JSON: {"AgentName": "response text"}.
        #[arg(long)]
        canned: Option<String>,
    },
    /// Serve a workflow as an A2A v1.0 agent (Agent Card + message/send).
    Serve {
        workflow: String,
        #[arg(long, default_value = "18321")]
        port: u16,
        #[arg(long)]
        agents_dir: Option<String>,
        #[arg(long, value_enum, default_value = "stub")]
        adapter: Adapter,
        #[arg(long, value_enum, default_value = "auto")]
        checkpoint: CheckpointMode,
        #[arg(long, default_value = "lfw/operator")]
        actor: String,
        #[arg(long, default_value = "10000")]
        max_steps: usize,
        /// Canned stub responses as JSON: {"AgentName": "response text"}.
        #[arg(long)]
        canned: Option<String>,
    },
}

#[derive(ValueEnum, Clone, Copy)]
enum Adapter {
    Stub,
    Router,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum CheckpointMode {
    Auto,
    Ask,
    Deny,
}

fn load_agents(dir: &Option<String>) -> HashMap<String, schema::AgentDoc> {
    let mut map = HashMap::new();
    let Some(dir) = dir else { return map };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            eprintln!("warning: cannot read agents dir {dir}: {err}");
            return map;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("yaml")
            && path.extension().and_then(|e| e.to_str()) != Some("yml")
        {
            continue;
        }
        match schema::load_agent(&path.to_string_lossy()) {
            Ok(doc) => {
                let name = if doc.name.is_empty() {
                    path.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string()
                } else {
                    doc.name.clone()
                };
                map.insert(name, doc);
            }
            Err(e) => eprintln!("warning: skipping {}: {e}", path.display()),
        }
    }
    map
}

fn validate(workflow: &str, agents_dir: &Option<String>) -> Result<(), String> {
    let doc = schema::load_workflow(workflow).map_err(|e| e.to_string())?;
    let trigger = doc.trigger.as_ref().ok_or("workflow has no trigger")?;
    if !trigger.is_conversation_start() {
        return Err(format!("unsupported trigger kind: {}", trigger.kind));
    }
    let agents = load_agents(agents_dir);
    let mut errors: Vec<String> = vec![];
    let mut ids: HashMap<String, usize> = HashMap::new();

    fn check_actions(
        actions: &[Action],
        agents: &HashMap<String, schema::AgentDoc>,
        ids: &mut HashMap<String, usize>,
        errors: &mut Vec<String>,
        ctx: &str,
    ) {
        for a in actions {
            let id = a.id();
            if id != "<unknown>" && !id.is_empty() {
                *ids.entry(id.to_string()).or_insert(0) += 1;
            }
            match a {
                Action::InvokeAzureAgent(x) | Action::InvokeAgent(x) => {
                    // Expression-valued names (e.g. =First(Local.NextSpeaker).name)
                    // resolve at run time; only static names are checked here.
                    if !x.agent.name.starts_with('=') && !agents.contains_key(&x.agent.name) {
                        errors.push(format!("{ctx}: action '{}' references undefined agent '{}'",
                            x.id, x.agent.name));
                    }
                    if let Some(el) = &x.input.external_loop {
                        if let Err(e) = expr::eval_condition(&el.when,
                            &expr::Scopes::root(&Value::Null, &Value::Null, &HashMap::new()))
                        {
                            // Only flag syntax errors, not missing vars (they resolve at run).
                            if e.contains("unexpected") || e.contains("unterminated") {
                                errors.push(format!("{ctx}: action '{}' externalLoop syntax: {e}", x.id));
                            }
                        }
                    }
                }
                Action::ConditionGroup(g) => {
                    for c in &g.conditions {
                        if let Err(e) = expr::eval_condition(&c.condition,
                            &expr::Scopes::root(&Value::Null, &Value::Null, &HashMap::new()))
                        {
                            if e.contains("unexpected") || e.contains("unterminated") {
                                errors.push(format!("{ctx}: condition '{}' syntax: {e}", c.id));
                            }
                        }
                        check_actions(&c.actions, agents, ids, errors,
                            &format!("{ctx}/condition '{}'", c.id));
                    }
                }
                Action::GotoAction(g) => {
                    if g.action_id.is_empty() {
                        errors.push(format!("{ctx}: goto '{}' has empty actionId", g.id));
                    }
                }
                Action::Unknown => errors.push(format!("{ctx}: unknown action kind near id '{id}'")),
                _ => {}
            }
        }
    }

    check_actions(&trigger.actions, &agents, &mut ids, &mut errors, "trigger");
    // goto targets must exist at top level
    fn check_gotos(actions: &[Action], ids: &HashMap<String, usize>, errors: &mut Vec<String>) {
        for a in actions {
            match a {
                Action::GotoAction(g) if !ids.contains_key(&g.action_id) => {
                    errors.push(format!("goto '{}' targets unknown action '{}'", g.id, g.action_id));
                }
                Action::ConditionGroup(g) => {
                    for c in &g.conditions { check_gotos(&c.actions, ids, errors); }
                }
                _ => {}
            }
        }
    }
    check_gotos(&trigger.actions, &ids, &mut errors);
    for (id, n) in &ids {
        if *n > 1 {
            errors.push(format!("duplicate action id '{id}' ({n}x)"));
        }
    }
    if errors.is_empty() {
        println!("VALID: {} ({} actions, {} agents known)",
            workflow, ids.len(), agents.len());
        Ok(())
    } else {
        for e in &errors {
            eprintln!("error: {e}");
        }
        Err(format!("{} validation error(s)", errors.len()))
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    workflow: &str,
    agents_dir: &Option<String>,
    adapter: Adapter,
    input: &Option<String>,
    checkpoint: CheckpointMode,
    actor: &str,
    receipts_dir: &Option<String>,
    max_steps: usize,
    canned: &Option<String>,
) -> Result<(), String> {
    let doc = schema::load_workflow(workflow).map_err(|e| e.to_string())?;
    let workflow_id = std::path::Path::new(workflow)
        .file_stem().and_then(|s| s.to_str()).unwrap_or("workflow").to_string();
    let trigger = doc.trigger.ok_or("workflow has no trigger")?;
    let agents = load_agents(agents_dir);
    let input_val: Value = match input {
        Some(s) => serde_json::from_str(s).map_err(|e| format!("bad --input JSON: {e}"))?,
        None => Value::Object(Default::default()),
    };
    let canned_map: HashMap<String, String> = match canned {
        Some(s) => serde_json::from_str(s).map_err(|e| format!("bad --canned JSON: {e}"))?,
        None => HashMap::new(),
    };
    let stub;
    let router;
    let adapter_ref: &dyn agent::AgentAdapter = match adapter {
        Adapter::Stub => { stub = StubAdapter::new(canned_map); &stub }
        Adapter::Router => { router = RouterAdapter::from_env(); &router }
    };
    let run_id = format!("run-{}", &receipt::sha256_hex(&format!("{}{:?}",
        workflow_id, std::time::SystemTime::now()))[..12]);
    let cfg = RunConfig {
        workflow_id: workflow_id.clone(),
        run_id: run_id.clone(),
        actor: actor.to_string(),
        conversation_id: format!("conv-{run_id}"),
        input: input_val,
        agents,
        adapter: adapter_ref,
        checkpoint: match checkpoint {
            CheckpointMode::Auto => CheckpointPolicy::AutoApprove,
            CheckpointMode::Ask => CheckpointPolicy::AskStdin,
            CheckpointMode::Deny => CheckpointPolicy::Deny,
        },
        max_steps,
        receipts_dir: receipts_dir.clone(),
    };
    let report = Executor::new(cfg).run(&trigger.actions)?;
    println!("run {} verdict: {}", report.run_id, report.verdict.as_str());
    println!("steps executed: {}", report.steps.iter().filter(|s| s.executed).count());
    for s in &report.steps {
        println!("  [{}] {} {} — {}", s.verdict.as_str(), s.action_kind, s.action_id, s.note);
    }
    if !report.activities.is_empty() {
        println!("activities:");
        for a in &report.activities {
            println!("  {a}");
        }
    }
    if let Some(p) = &report.receipts_path {
        println!("receipts: {p}");
    }
    if report.verdict != ontology::Verdict::Proven {
        return Err(format!("run ended {}", report.verdict.as_str()));
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let res = match cli.cmd {
        Cmd::Validate { workflow, agents_dir } => validate(&workflow, &agents_dir),
        Cmd::Run { workflow, agents_dir, adapter, input, checkpoint, actor,
                   receipts_dir, max_steps, canned } =>
            run(&workflow, &agents_dir, adapter, &input, checkpoint, &actor,
                &receipts_dir, max_steps, &canned),
        Cmd::Serve { workflow, port, agents_dir, adapter, checkpoint, actor,
                     max_steps, canned } => {
            (|| -> Result<(), String> {
                let doc = schema::load_workflow(&workflow).map_err(|e| e.to_string())?;
                let workflow_id = std::path::Path::new(&workflow)
                    .file_stem().and_then(|s| s.to_str()).unwrap_or("workflow").to_string();
                if doc.trigger.is_none() {
                    return Err("workflow has no trigger".into());
                }
                let canned_map: HashMap<String, String> = match canned {
                    Some(s) => serde_json::from_str(&s).map_err(|e| format!("bad --canned JSON: {e}"))?,
                    None => HashMap::new(),
                };
                serve::serve(serve::ServeConfig {
                    workflow_path: workflow.clone(),
                    workflow_id: workflow_id.clone(),
                    agents: load_agents(&agents_dir),
                    use_router: matches!(adapter, Adapter::Router),
                    checkpoint: match checkpoint {
                        CheckpointMode::Auto => CheckpointPolicy::AutoApprove,
                        CheckpointMode::Ask => CheckpointPolicy::AskStdin,
                        CheckpointMode::Deny => CheckpointPolicy::Deny,
                    },
                    actor: actor.clone(),
                    port,
                    base_url: format!("http://127.0.0.1:{port}"),
                    canned: canned_map,
                    max_steps,
                })
            })()
        }
    };
    if let Err(e) = res {
        eprintln!("lfw: {e}");
        std::process::exit(1);
    }
}
