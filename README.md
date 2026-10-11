# lfw — Lucidota Flows

Microsoft Agent Framework **declarative workflows**, executed by a deterministic
Rust engine with ontology-grounded receipts. Orchestration lives in versioned
YAML; every action seals a `lucidota-receipt/1` envelope; every step carries a
trinary verdict (proven / disproven / unknown).

Studied from the source: `microsoft/agent-framework`
(`declarative-agents/workflow-samples/`, `declarative-agents/agent-samples/`),
2026-10-11. Field names match the repo — the blog sketch was illustrative, the
samples are the schema.

## Layout

- `src/schema.rs` — Workflow + Agent (`kind: Prompt`) YAML parsing
- `src/expr.rs` — expression language (`=Local.x`, `Not()/And()/Or()` + `&&`/`||`,
  comparisons, arithmetic `+ - * / %`, `&` concat, `$"..."` interpolation,
  array/object literals, `UserMessage()`, `MessageText()`, `Concat()`,
  `ForAll()` with bare-field lambdas, `First()`, `Search()`, `CountRows()`,
  `{Local.x}` / `#{Local.x}` / `{Local.x}`-map template shorthand)
- `src/exec.rs` — deterministic executor (branching, goto, loop guard)
- `src/receipt.rs` — `lucidota-receipt/1` envelope, hash-chained
- `src/ontology.rs` — workflow concepts → the 15 system primitives + trinary
- `src/agent.rs` — adapters: `stub` (deterministic) / `router` (ai-router)
- `src/events.rs` — eventd outbox emission (events, never timers)
- `samples/` — `invoice-triage.yaml` + `agents/TriageAgent.yaml`

## Use

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build

# lint a workflow (the validator the ecosystem doesn't ship yet)
./target/debug/lfw validate samples/invoice-triage.yaml --agents-dir samples/agents

# run it offline with canned agent output
./target/debug/lfw run samples/invoice-triage.yaml --agents-dir samples/agents \
  --input '{"InvoiceText": "Acme invoice total $15,000 for servers"}' \
  --canned '{"TriageAgent": "{\"total\": 15000, \"category\": \"hardware\"}"}' \
  --checkpoint auto --receipts-dir runs

# run it for real through ai-router (DeepSeek-first, surrogate auth)
./target/debug/lfw run samples/invoice-triage.yaml --agents-dir samples/agents \
  --adapter router --checkpoint ask --receipts-dir runs
```

Microsoft's own samples parse too (schema compat):

```bash
./target/debug/lfw validate ~/workspace/research/agent-framework/declarative-agents/workflow-samples/Marketing.yaml
./target/debug/lfw validate ~/workspace/research/agent-framework/declarative-agents/workflow-samples/CustomerSupport.yaml
```

## Semantics worth knowing

- `GotoAction` jumps by action `id` within the top-level action list — including
  out of nested `ConditionGroup` branches, as the CustomerSupport sample does.
- A false condition is **not** a failure. Skipped branches are `Unknown` and
  don't vote in the run verdict (master invariant: no stronger semantic status
  than provenance warrants).
- A failed agent step seals an `established` receipt (the *observation* is
  vouched for) with the failure in the payload and the step verdict
  `Disproven`.
- `HumanCheckpoint` is AUTHORITY, not capability: the engine never approves on
  its own. `--checkpoint ask` consults the human at the terminal; `deny` halts
  the run; `auto` is for pipelines/tests.
- `max_steps` (default 10000) is a liveness guard: exceeding it halts the run
  as `Disproven` with evidence, never a hang.
- `=Env.X` reads are BOUNDARY crossings and are recorded in receipts.

## Stack integration

See `INTEGRATION.md` for the full ontology mapping, receipt flow, eventd
wiring, and ledger notes.
