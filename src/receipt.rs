//! `lucidota-receipt/1` envelope for workflow step receipts.
//!
//! Spec: `~/workspace/proof-ledger/RECEIPT-ENVELOPE.md` (Oct-8 repair wave).
//! Bespoke claim logic, boring envelope. Every workflow action emits one
//! envelope per terminal transition, hash-chained (`prev_hash`).
//!
//! Status vocabulary (from the spec, disjoint by construction):
//!   - `claimed`      — chain opened, no terminal observation yet.
//!   - `established`  — terminal observation present, chain verifies.
//!                      The guest's success/failure is ORTHOGONAL and lives
//!                      in the payload; a failed step is still `established`.
//!   - `authorized`   — sealing authority endorsed the receipt.

use chrono::Utc;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const ENVELOPE: &str = "lucidota-receipt/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptStatus {
    Claimed,
    Established,
    Authorized,
}

impl ReceiptStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReceiptStatus::Claimed => "claimed",
            ReceiptStatus::Established => "established",
            ReceiptStatus::Authorized => "authorized",
        }
    }
}

/// Canonical JSON: keys sorted recursively, compact, no floats.
/// Payloads in this crate never contain floats; encountering one is an error.
pub fn canonical(v: &Value) -> Result<String, String> {
    fn write(v: &Value, out: &mut String) -> Result<(), String> {
        match v {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                if n.is_f64() {
                    return Err("canonical JSON forbids floats".into());
                }
                out.push_str(&n.to_string());
            }
            Value::String(s) => {
                out.push('"');
                for c in s.chars() {
                    match c {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                        c => out.push(c),
                    }
                }
                out.push('"');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    write(x, out)?;
                }
                out.push(']');
            }
            Value::Object(o) => {
                out.push('{');
                let mut keys: Vec<&String> = o.keys().collect();
                keys.sort();
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 { out.push(','); }
                    write(&Value::String((*k).clone()), out)?;
                    out.push(':');
                    write(&o[*k], out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    }
    let mut out = String::new();
    write(v, &mut out)?;
    Ok(out)
}

pub fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    format!("{:x}", h.finalize())
}

/// A sealed envelope. `seal` covers the canonical envelope minus itself.
#[derive(Debug, Clone)]
pub struct Envelope {
    pub env: &'static str,
    pub ts: String,
    pub actor: String,
    pub claim_id: String,
    pub status: ReceiptStatus,
    pub payload: Value,
    pub payload_hash: String,
    pub prev_hash: String,
    pub seal: String,
}

impl Envelope {
    pub fn seal_new(
        actor: &str,
        claim_id: &str,
        status: ReceiptStatus,
        payload: Value,
        prev_hash: &str,
    ) -> Result<Self, String> {
        let payload_hash = sha256_hex(&canonical(&payload)?);
        let ts = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut body = Map::new();
        body.insert("env".into(), Value::String(ENVELOPE.into()));
        body.insert("ts".into(), Value::String(ts.clone()));
        body.insert("actor".into(), Value::String(actor.into()));
        body.insert("claim_id".into(), Value::String(claim_id.into()));
        body.insert("status".into(), Value::String(status.as_str().into()));
        body.insert("payload".into(), payload.clone());
        body.insert("payload_hash".into(), Value::String(payload_hash.clone()));
        body.insert("prev_hash".into(), Value::String(prev_hash.into()));
        let seal = sha256_hex(&canonical(&Value::Object(body.clone()))?);
        Ok(Envelope {
            env: ENVELOPE,
            ts,
            actor: actor.into(),
            claim_id: claim_id.into(),
            status,
            payload,
            payload_hash,
            prev_hash: prev_hash.into(),
            seal,
        })
    }

    pub fn to_value(&self) -> Value {
        serde_json::json!({
            "env": self.env,
            "ts": self.ts,
            "actor": self.actor,
            "claim_id": self.claim_id,
            "status": self.status.as_str(),
            "payload": self.payload,
            "payload_hash": self.payload_hash,
            "prev_hash": self.prev_hash,
            "seal": self.seal,
        })
    }

    /// Verify chain linkage + payload hash + seal. Structural first, per spec.
    pub fn verify(&self) -> Result<(), String> {
        if self.env != ENVELOPE {
            return Err(format!("bad env: {}", self.env));
        }
        if sha256_hex(&canonical(&self.payload)?) != self.payload_hash {
            return Err("payload_hash mismatch".into());
        }
        let mut body = Map::new();
        body.insert("env".into(), Value::String(self.env.into()));
        body.insert("ts".into(), Value::String(self.ts.clone()));
        body.insert("actor".into(), Value::String(self.actor.clone()));
        body.insert("claim_id".into(), Value::String(self.claim_id.clone()));
        body.insert("status".into(), Value::String(self.status.as_str().into()));
        body.insert("payload".into(), self.payload.clone());
        body.insert("payload_hash".into(), Value::String(self.payload_hash.clone()));
        body.insert("prev_hash".into(), Value::String(self.prev_hash.clone()));
        if sha256_hex(&canonical(&Value::Object(body))?) != self.seal {
            return Err("seal mismatch".into());
        }
        Ok(())
    }
}

/// Append-only receipt chain for one workflow run.
pub struct Chain {
    pub actor: String,
    receipts: Vec<Envelope>,
}

impl Chain {
    pub fn new(actor: &str) -> Self {
        Chain { actor: actor.into(), receipts: Vec::new() }
    }

    pub fn seal(
        &mut self,
        claim_id: &str,
        status: ReceiptStatus,
        payload: Value,
    ) -> Result<&Envelope, String> {
        let prev = self.receipts.last().map(|e| e.seal.clone()).unwrap_or_else(|| "GENESIS".into());
        let env = Envelope::seal_new(&self.actor, claim_id, status, payload, &prev)?;
        self.receipts.push(env);
        Ok(self.receipts.last().unwrap())
    }

    pub fn verify_chain(&self) -> Result<(), String> {
        let mut prev = "GENESIS";
        for e in &self.receipts {
            e.verify()?;
            if e.prev_hash != prev {
                return Err(format!("chain break at {}", e.claim_id));
            }
            prev = &e.seal;
        }
        Ok(())
    }

    pub fn receipts(&self) -> &[Envelope] { &self.receipts }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn seal_verify_roundtrip() {
        let mut c = Chain::new("lfw/test");
        c.seal("step-1", ReceiptStatus::Claimed, json!({"action": "invoke"})).unwrap();
        c.seal("step-1", ReceiptStatus::Established, json!({"action": "invoke", "outcome": "ok"})).unwrap();
        assert!(c.verify_chain().is_ok());
        assert_eq!(c.receipts().len(), 2);
    }

    #[test]
    fn canonical_key_order() {
        let v = json!({"b": 1, "a": {"z": 2, "a": 1}});
        assert_eq!(canonical(&v).unwrap(), r#"{"a":{"a":1,"z":2},"b":1}"#);
    }

    #[test]
    fn floats_rejected() {
        assert!(canonical(&json!(1.5)).is_err());
    }

    #[test]
    fn tamper_detected() {
        let mut c = Chain::new("lfw/test");
        c.seal("s", ReceiptStatus::Established, json!({"x": 1})).unwrap();
        let mut bad = c.receipts()[0].clone();
        bad.payload = json!({"x": 2});
        assert!(bad.verify().is_err());
    }
}
