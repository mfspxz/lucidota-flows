//! `lfw serve` — expose a declarative workflow as an A2A v1.0 agent.
//!
//! The other half of the corner: lfw doesn't just *call* A2A agents, it
//! *is* one. Any A2A client (Google ADK, LangGraph, another lfw) can
//! discover the workflow at `/.well-known/agent.json` and drive it with
//! `message/send`.
//!
//! The incoming message text lands in `Local.A2aInput`; the completed task
//! carries the run verdict, step verdicts, and activities as artifacts.
//! Runs are synchronous — `message/send` returns the terminal task, which is
//! also retrievable via `tasks/get`.

use crate::agent::{AgentAdapter, RouterAdapter, StubAdapter};
use crate::exec::{CheckpointPolicy, Executor, RunConfig};
use crate::ontology::Verdict;
use crate::schema::{self, AgentDoc};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Method, Response, Server};

pub struct ServeConfig {
    pub workflow_path: String,
    pub workflow_id: String,
    pub agents: HashMap<String, AgentDoc>,
    pub use_router: bool,
    pub checkpoint: CheckpointPolicy,
    pub actor: String,
    pub port: u16,
    pub base_url: String,
    pub canned: HashMap<String, String>,
    pub max_steps: usize,
}

type Tasks = Arc<Mutex<HashMap<String, Value>>>;

fn json_response(v: &Value) -> Response<std::io::Cursor<Vec<u8>>> {
    let body = v.to_string().into_bytes();
    Response::from_data(body)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap())
}

fn rpc_ok(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_err(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn message_text(msg: &Value) -> String {
    msg.get("parts")
        .and_then(|p| p.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn run_workflow(cfg: &ServeConfig, input_text: &str) -> (String, Value) {
    let doc = match schema::load_workflow(&cfg.workflow_path) {
        Ok(d) => d,
        Err(e) => {
            let task_id = format!("task-{}", &crate::receipt::sha256_hex(&format!("err{:?}", std::time::SystemTime::now()))[..12]);
            let task = json!({"id": task_id, "status": {"state": "failed"},
                              "artifacts": [{"parts": [{"kind": "text", "text": format!("workflow load: {e}")}]}]});
            return (task_id, task);
        }
    };
    let trigger = match doc.trigger {
        Some(t) => t,
        None => {
            let task_id = "task-err".to_string();
            let task = json!({"id": task_id, "status": {"state": "failed"},
                              "artifacts": [{"parts": [{"kind": "text", "text": "no trigger"}]}]});
            return (task_id, task);
        }
    };
    let stub;
    let router;
    let adapter: &dyn AgentAdapter = if cfg.use_router {
        router = RouterAdapter::from_env();
        &router
    } else {
        stub = StubAdapter::new(cfg.canned.clone());
        &stub
    };
    let run_id = format!("run-{}", &crate::receipt::sha256_hex(&format!("{}{:?}", cfg.workflow_id, std::time::SystemTime::now()))[..12]);
    let run_cfg = RunConfig {
        workflow_id: cfg.workflow_id.clone(),
        run_id: run_id.clone(),
        actor: cfg.actor.clone(),
        conversation_id: format!("conv-{run_id}"),
        input: json!({"A2aInput": input_text}),
        agents: cfg.agents.clone(),
        adapter,
        checkpoint: cfg.checkpoint,
        max_steps: cfg.max_steps,
        receipts_dir: None,
    };
    let task_id = format!("task-{}", &run_id[4..]);
    let report = Executor::new(run_cfg).run(&trigger.actions);
    let task = match report {
        Ok(r) => {
            let state = match r.verdict {
                Verdict::Proven => "completed",
                _ => "failed",
            };
            let summary = json!({
                "verdict": r.verdict.as_str(),
                "activities": r.activities,
                "steps": r.steps.iter().map(|s| json!({
                    "action": s.action_id, "kind": s.action_kind,
                    "verdict": s.verdict.as_str(), "note": s.note,
                })).collect::<Vec<_>>(),
            });
            json!({"id": task_id, "status": {"state": state},
                   "artifacts": [{"parts": [{"kind": "text",
                                             "text": serde_json::to_string_pretty(&summary).unwrap_or_default()}]}]})
        }
        Err(e) => json!({"id": task_id, "status": {"state": "failed"},
                         "artifacts": [{"parts": [{"kind": "text", "text": format!("run error: {e}")}]}]}),
    };
    (task_id, task)
}

pub fn serve(cfg: ServeConfig) -> Result<(), String> {
    let addr = format!("127.0.0.1:{}", cfg.port);
    let server = Server::http(&addr).map_err(|e| format!("bind {addr}: {e}"))?;
    let tasks: Tasks = Arc::new(Mutex::new(HashMap::new()));
    let card = json!({
        "name": format!("lfw-{}", cfg.workflow_id),
        "description": format!("Declarative workflow '{}' served over A2A v1.0 by lfw", cfg.workflow_id),
        "url": cfg.base_url,
        "skills": [{"id": cfg.workflow_id, "name": cfg.workflow_id,
                    "description": "Run the workflow; message text becomes Local.A2aInput"}],
    });
    eprintln!("lfw serve: {} -> http://{}/", cfg.workflow_id, addr);
    eprintln!("card: http://{}/.well-known/agent.json", addr);

    for mut req in server.incoming_requests() {
        let url = req.url().to_string();
        let method = req.method().clone();
        if method == Method::Get && url == "/.well-known/agent.json" {
            req.respond(json_response(&card)).ok();
            continue;
        }
        if method == Method::Post && url == "/" {
            let mut body = String::new();
            use std::io::Read;
            req.as_reader().read_to_string(&mut body).ok();
            let env: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let id = env.get("id").cloned().unwrap_or(Value::Null);
            let resp = match env.get("method").and_then(|m| m.as_str()) {
                Some("message/send") => {
                    let text = env
                        .get("params").and_then(|p| p.get("message"))
                        .map(message_text).unwrap_or_default();
                    let (task_id, task) = run_workflow(&cfg, &text);
                    tasks.lock().unwrap().insert(task_id, task.clone());
                    rpc_ok(&id, task)
                }
                Some("tasks/get") => {
                    let tid = env.get("params").and_then(|p| p.get("id"))
                        .and_then(|i| i.as_str()).unwrap_or("");
                    match tasks.lock().unwrap().get(tid) {
                        Some(t) => rpc_ok(&id, t.clone()),
                        None => rpc_err(&id, -32002, "task not found"),
                    }
                }
                Some("tasks/cancel") => {
                    rpc_ok(&id, json!({"id": env.get("params").and_then(|p| p.get("id")),
                                               "status": {"state": "canceled"}}))
                }
                Some(m) => rpc_err(&id, -32601, &format!("unknown method {m}")),
                None => rpc_err(&id, -32600, "not JSON-RPC"),
            };
            req.respond(json_response(&resp)).ok();
            continue;
        }
        req.respond(Response::from_string("not found").with_status_code(404)).ok();
    }
    Ok(())
}
