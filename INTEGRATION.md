# Integration: lfw × the LUCIDOTA stack

## Ontology mapping (15 primitives)

Every Microsoft declarative-workflow concept lands on exactly one system
primitive (`~/workspace/system-ontology/ONTOLOGY.md`). The engine enforces the
mapping at runtime, not just in docs.

| Workflow concept | Primitive | How the engine honors it |
|---|---|---|
| Workflow YAML file | ARTIFACT | content-addressed (sha256); `lfw validate` diffs cleanly in PRs |
| `flow:` / conditions | POLICY | versioned data, auditable; conditions parse-checked by the validator |
| A workflow run | EXECUTION | `run-<hash>` id; the receipt chain is the execution's audit trail |
| Each action firing | EVENT | `workflow.action.claimed` → `workflow.action.established` on the eventd outbox; timestamped, ordered, immutable |
| `Local.*` variables | STATE | persisted across steps; desired (declared) vs observed (set) distinguished in receipts |
| Agent `name:` in YAML | IDENTITY | claimed at parse; established only when a response arrives bearing provenance (model id, ts, seal) |
| Agent response | EVIDENCE | admitted only with provenance; a caller saying "FACTUAL" produces a claim, never evidence |
| HumanCheckpoint | AUTHORITY | the standing right to decide; engine never self-approves; denial halts the run |
| Tools / MCP `approvalMode` | CAPABILITY | attenuated, never ambiently inferred (parsed; enforcement is the adapter's job) |
| `=Env.*`, connection endpoints | BOUNDARY | every read recorded in the step receipt as a boundary crossing |
| MCP / HTTP tool protocols | PROTOCOL | versioned contract across the boundary (adapter surface) |
| Step outcome | trinary | Proven / Disproven / Unknown per step; see below |
| InvokeAgent spend | RESOURCE | model id + latency + output chars in every invoke receipt; human attention consumed at checkpoints |

## Trinary verdicts

- **Proven** — the step ran and produced its terminal observation (condition
  true and branch executed cleanly; agent responded; variable set).
- **Disproven** — the step ran and the observation contradicts the claim
  (agent errored; condition expression invalid; checkpoint denied; loop guard
  tripped; receipt chain failed self-verification).
- **Unknown** — the step never executed (branch not taken; `externalLoop.when`
  false; unknown action kind skipped), or the receipt is `claimed` with no
  terminal observation yet.

Run verdict folds executed steps only: any `Disproven` disproves the run;
all-`Proven` proves it; otherwise `Unknown`. Skipped steps don't vote — this
is the frozen master invariant in code: *a representation may not silently
acquire a stronger semantic status than its provenance warrants.*

## Receipts (`lucidota-receipt/1`)

Spec: `~/workspace/proof-ledger/RECEIPT-ENVELOPE.md`. Per action the engine
seals:

1. `claimed` — chain opened, no terminal observation (covers infra errors that
   pre-empt a terminal state).
2. `established` — terminal observation present, chain verifies. The guest's
   exit code is orthogonal: a failed agent step is `established`, with the
   failure in `payload.detail` and `verdict: disproven`.

Envelopes are canonical JSON (keys sorted, compact, no floats), sha256
`payload_hash`, `prev_hash` chaining from `GENESIS`, `seal` over the canonical
envelope-minus-seal. The executor self-verifies the chain before reporting;
a broken chain forces the run verdict to `Disproven`. Receipts persist as
JSONL under `--receipts-dir/<run-id>/receipts.jsonl`.

Status vocabulary note: `authorized` (endorsement axis) is reserved for the
sealing authority's endorsement and is not minted by the engine today.

## eventd (events, never timers)

The engine appends to `~/workspace/eventd/state/events.jsonl`:

- `workflow.started` (workflow id, run id, artifact hash)
- `workflow.action.claimed` / `workflow.action.established` (verdict + seal)
- `workflow.checkpoint.requested` (actionable — the hook layer wakes an agent)
- `workflow.completed` (verdict, steps executed)

No polling, no cron. A file watch on the workflow YAML plus these outbox
events is the entire driving mechanism; the `eventd-alerts` hook wakes an
agent only on actionable kinds (`checkpoint.requested`, failures).

## Provider routing

`--adapter router` shells to the sanctioned `router-call.py` (authd surrogate,
never raw keys) against `https://ai-router.cutecity.workers.dev`
(OpenAI-compatible `/v1/chat/completions`). Default model `deepseek-chat`
(standing order: DeepSeek is the money; override with `LFW_MODEL`). The agent's
`model.id` from YAML passes through as the requested model. Every invoke
receipt records the *served* model, latency, and output size — model behavior
is a measured metric, and these receipts feed `~/workspace/model-behavior/`
entries.

`--adapter stub` is deterministic (canned responses or echo) for tests and
offline runs.

## Ledger

Receipt JSONL files are the durable record; ingesting them into `~/ledger/`
is a separate explicit step (`ledger.py` append), not automatic — the engine
does not write to the ledger unasked. The `claim_id` namespace
`<run-id>/<action-id>` is stable for cross-referencing.

## What this is not (honest boundaries)

- YAML covers static orchestration. Dynamic routing driven by runtime data
  shape belongs in code — the blog's own line, adopted as policy.
- `HumanCheckpoint` semantics (pause/resume with persisted state) are v1:
  `ask` blocks the terminal; durable pause/resume across process restarts is
  future work (state snapshot + rehydrate).
- MCP tool *execution* is parsed, not executed: tool calls inside agent turns
  are the provider's business; lfw governs the orchestration layer.
- Microsoft's escape-hatch seam (YAML node → custom code → back) is not yet
  modeled; the adapter trait is the intended seam.
