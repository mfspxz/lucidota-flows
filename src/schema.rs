//! Microsoft Agent Framework declarative-workflow YAML schema, parsed in Rust.
//!
//! Source of truth: the `microsoft/agent-framework` repo
//! (`declarative-agents/workflow-samples/*.yaml`,
//! `declarative-agents/agent-samples/**/*.yaml`), studied 2026-10-11.
//! Field names below match the repo; the illustrative blog sketch was
//! verified against these real samples. Parsing is permissive on unknown
//! fields so schema drift degrades to `Unknown`, never to a panic.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Workflows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WorkflowDoc {
    pub kind: String,
    #[serde(default)]
    pub trigger: Option<Trigger>,
    /// Top-level action list for non-trigger documents (kept for symmetry).
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Trigger {
    pub kind: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub actions: Vec<Action>,
}

impl Trigger {
    pub fn is_conversation_start(&self) -> bool {
        self.kind == "OnConversationStart"
    }
}

// ---------------------------------------------------------------------------
// Actions — one variant per `kind:` seen in the repo samples.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind")]
pub enum Action {
    InvokeAzureAgent(InvokeAgent),
    /// Alias some forks use; same semantics.
    InvokeAgent(InvokeAgent),
    ConditionGroup(ConditionGroup),
    GotoAction(GotoAction),
    SetVariable(SetVariable),
    SendActivity(SendActivity),
    CreateConversation(CreateConversation),
    EndWorkflow(EndWorkflow),
    /// Clears a variable back to null (DeepResearch sample).
    ResetVariable(ResetVariable),
    /// Sets a variable from a literal text template (DeepResearch sample).
    SetTextVariable(SetTextVariable),
    /// Ends the conversation (DeepResearch sample).
    EndConversation(EndConversation),
    /// Checkpoint action: human approval gate. Microsoft's 1.0 announcement
    /// describes these as declarative config ("when people step in").
    HumanCheckpoint(HumanCheckpoint),
    #[serde(other)]
    Unknown,
}

impl Action {
    pub fn id(&self) -> &str {
        match self {
            Action::InvokeAzureAgent(a) | Action::InvokeAgent(a) => &a.id,
            Action::ConditionGroup(a) => &a.id,
            Action::GotoAction(a) => &a.id,
            Action::SetVariable(a) => &a.id,
            Action::SendActivity(a) => &a.id,
            Action::CreateConversation(a) => &a.id,
            Action::EndWorkflow(a) => &a.id,
            Action::ResetVariable(a) => &a.id,
            Action::SetTextVariable(a) => &a.id,
            Action::EndConversation(a) => &a.id,
            Action::HumanCheckpoint(a) => &a.id,
            Action::Unknown => "<unknown>",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct InvokeAgent {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "conversationId", default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub agent: AgentRef,
    #[serde(default)]
    pub input: InvokeInput,
    #[serde(default)]
    pub output: InvokeOutput,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct AgentRef {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct InvokeInput {
    #[serde(rename = "externalLoop", default)]
    pub external_loop: Option<ExternalLoop>,
    #[serde(default)]
    pub arguments: HashMap<String, String>,
    #[serde(default)]
    pub messages: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ExternalLoop {
    #[serde(default)]
    pub when: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct InvokeOutput {
    #[serde(rename = "responseObject", default)]
    pub response_object: Option<String>,
    #[serde(default)]
    pub messages: Option<String>,
    #[serde(rename = "autoSend", default)]
    pub auto_send: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ConditionGroup {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct Condition {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub condition: String,
    #[serde(default)]
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct GotoAction {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "actionId", default)]
    pub action_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SetVariable {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub variable: String,
    /// Any YAML scalar: `=expr` evaluates, other scalars land literally.
    #[serde(default)]
    pub value: serde_yaml::Value,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SendActivity {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub activity: ActivityText,
}

/// `activity:` accepts a plain template string OR the flow-map template
/// shorthand `activity: {Local.SomePath}` (DeepResearch sample) — a
/// single-key map whose key is the expression to render.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum ActivityText {
    Text(String),
    Template(std::collections::HashMap<String, serde_json::Value>),
}

impl Default for ActivityText {
    fn default() -> Self {
        ActivityText::Text(String::new())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct CreateConversation {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "conversationId", default)]
    pub conversation_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct EndWorkflow {
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ResetVariable {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub variable: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct SetTextVariable {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub variable: String,
    #[serde(default)]
    pub value: serde_yaml::Value,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct EndConversation {
    #[serde(default)]
    pub id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct HumanCheckpoint {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub checkpoint_type: String,
    #[serde(default)]
    pub prompt: String,
    /// Name of the boolean variable the verdict lands in (Local.<name>).
    #[serde(rename = "verdictVariable", default)]
    pub verdict_variable: Option<String>,
}

// ---------------------------------------------------------------------------
// Agents (`kind: Prompt`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AgentDoc {
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub model: Option<ModelRef>,
    #[serde(default)]
    pub tools: Vec<ToolRef>,
    #[serde(rename = "outputSchema", default)]
    pub output_schema: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ModelRef {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub options: HashMap<String, serde_json::Value>,
    #[serde(default)]
    pub connection: Option<ConnectionRef>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ConnectionRef {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub endpoint: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct ToolRef {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub url: String,
    #[serde(rename = "approvalMode", default)]
    pub approval_mode: Option<HashMap<String, String>>,
    #[serde(rename = "allowedTools", default)]
    pub allowed_tools: Vec<String>,
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum LoadError {
    Io(std::io::Error),
    Yaml(serde_yaml::Error),
    WrongKind { expected: &'static str, got: String },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Io(e) => write!(f, "io: {e}"),
            LoadError::Yaml(e) => write!(f, "yaml: {e}"),
            LoadError::WrongKind { expected, got } => {
                write!(f, "wrong kind: expected {expected}, got {got}")
            }
        }
    }
}

impl std::error::Error for LoadError {}

pub fn load_workflow(path: &str) -> Result<WorkflowDoc, LoadError> {
    let text = std::fs::read_to_string(path).map_err(LoadError::Io)?;
    let doc: WorkflowDoc = serde_yaml::from_str(&text).map_err(LoadError::Yaml)?;
    if doc.kind != "Workflow" {
        return Err(LoadError::WrongKind {
            expected: "Workflow",
            got: doc.kind.clone(),
        });
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schema compat: Microsoft's own samples must parse. Agent refs are
    /// validated separately (they live outside the workflow file).
    #[test]
    fn microsoft_samples_parse() {
        for name in ["Marketing.yaml", "CustomerSupport.yaml", "DeepResearch.yaml",
                     "MathChat.yaml", "McpDocsResearch.yaml"] {
            let path = format!(
                "{}/workspace/research/agent-framework/declarative-agents/workflow-samples/{name}",
                std::env::var("HOME").unwrap());
            let doc = load_workflow(&path)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let trigger = doc.trigger.expect("trigger");
            assert!(trigger.is_conversation_start(), "{name}");
            assert!(!trigger.actions.is_empty(), "{name}");
        }
    }

    #[test]
    fn microsoft_agent_samples_parse() {
        for rel in ["declarative-agents/agent-samples/foundry/FoundryAgent.yaml",
                    "declarative-agents/agent-samples/foundry/MicrosoftLearnAgent.yaml"] {
            let path = format!("{}/workspace/research/agent-framework/{rel}",
                std::env::var("HOME").unwrap());
            let doc = load_agent(&path).unwrap_or_else(|e| panic!("{rel}: {e}"));
            assert!(!doc.instructions.is_empty(), "{rel}");
        }
    }
}

pub fn load_agent(path: &str) -> Result<AgentDoc, LoadError> {
    let text = std::fs::read_to_string(path).map_err(LoadError::Io)?;
    let doc: AgentDoc = serde_yaml::from_str(&text).map_err(LoadError::Yaml)?;
    if doc.kind != "Prompt" && doc.kind != "Agent" {
        return Err(LoadError::WrongKind {
            expected: "Prompt|Agent",
            got: doc.kind.clone(),
        });
    }
    Ok(doc)
}
