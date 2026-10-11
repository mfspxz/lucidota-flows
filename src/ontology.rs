//! Ontology mapping: Microsoft declarative-workflow concepts → the 15 system
//! primitives (`~/workspace/system-ontology/ONTOLOGY.md`).
//!
//! | Workflow concept              | Primitive    | Standing                                                  |
//! |-------------------------------|--------------|-----------------------------------------------------------|
//! | Workflow YAML file            | ARTIFACT     | content-addressed (sha256), versioned, diffable            |
//! | `flow:` / conditions          | POLICY       | data, versioned, auditable — never vibes                   |
//! | A workflow run                | EXECUTION    | where information meets the world; most lies live here     |
//! | Each action firing            | EVENT        | timestamped, ordered, immutable once recorded              |
//! | `Local.*` variables           | STATE        | persists; desired ≠ observed is the founding distinction   |
//! | Agent (`name:` in YAML)       | IDENTITY     | claimed, then established — never assumed from a name      |
//! | Agent response                | EVIDENCE     | only with provenance (model id, ts, seal); not assertions  |
//! | HumanCheckpoint               | AUTHORITY    | the standing right to *decide*; ≠ capability               |
//! | Tools / MCP (`approvalMode`)  | CAPABILITY   | granted, delegated, attenuated — never ambiently inferred  |
//! | `=Env.*`, connection endpoint | BOUNDARY     | every crossing is a verification event                     |
//! | MCP / HTTP tool protocols     | PROTOCOL     | versioned, canonicalized contract across a boundary        |
//! | Step outcome                  | trinary      | Proven / Disproven / Unknown — never binary                |
//! | InvokeAgent spend             | RESOURCE     | model id + tokens/cost recorded; human attention at gates  |
//!
//! Master invariant (frozen): *a representation may transform another
//! representation, but it may not silently acquire a stronger semantic
//! status than its provenance warrants.* Concretely: a skipped branch is
//! `Unknown`, never `Disproven`; a failed agent step is `Disproven` with
//! the failure as *evidence*, and its receipt is `established` (the
//! observation is what the receipt vouches for, per RECEIPT-ENVELOPE.md).

use crate::receipt::ReceiptStatus;

/// Trinary step/run verdict. `Unknown` is first-class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Proven,
    Disproven,
    Unknown,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Proven => "proven",
            Verdict::Disproven => "disproven",
            Verdict::Unknown => "unknown",
        }
    }

    /// A step that ran and produced its terminal observation.
    pub fn from_observation(success: bool) -> Self {
        if success { Verdict::Proven } else { Verdict::Disproven }
    }

    /// Fold step verdicts into a run verdict: any disproven step disproves
    /// the run; otherwise unknown unless every *executed* step proved.
    /// Steps never executed stay Unknown and do not poison the run.
    pub fn fold<'a>(steps: impl Iterator<Item = (bool, &'a Verdict)>) -> Self {
        let mut any_executed = false;
        let mut all_proven = true;
        for (executed, v) in steps {
            if !executed {
                continue; // skipped branch: Unknown, no vote
            }
            any_executed = true;
            match v {
                Verdict::Disproven => return Verdict::Disproven,
                Verdict::Unknown => all_proven = false,
                Verdict::Proven => {}
            }
        }
        if !any_executed {
            Verdict::Unknown
        } else if all_proven {
            Verdict::Proven
        } else {
            Verdict::Unknown
        }
    }

    /// Receipt status → verdict hint. `claimed` carries no terminal
    /// observation (Unknown); `established` defers to the payload outcome;
    /// `authorized` is an endorsement overlay and does not change the verdict.
    pub fn from_receipt(status: ReceiptStatus, payload_outcome_ok: Option<bool>) -> Self {
        match status {
            ReceiptStatus::Claimed => Verdict::Unknown,
            ReceiptStatus::Established => match payload_outcome_ok {
                Some(true) => Verdict::Proven,
                Some(false) => Verdict::Disproven,
                None => Verdict::Unknown,
            },
            ReceiptStatus::Authorized => Verdict::Unknown, // endorsement ≠ verdict
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_semantics() {
        use Verdict::*;
        // skipped steps don't vote
        assert_eq!(Verdict::fold([(true, &Proven), (false, &Unknown)].into_iter()), Proven);
        assert_eq!(Verdict::fold([(true, &Proven), (true, &Disproven)].into_iter()), Disproven);
        assert_eq!(Verdict::fold([(true, &Unknown)].into_iter()), Unknown);
        assert_eq!(Verdict::fold([(false, &Unknown)].into_iter()), Unknown);
        assert_eq!(Verdict::fold([].into_iter()), Unknown);
    }

    #[test]
    fn receipt_mapping() {
        use ReceiptStatus::*;
        assert_eq!(Verdict::from_receipt(Claimed, None), Verdict::Unknown);
        assert_eq!(Verdict::from_receipt(Established, Some(true)), Verdict::Proven);
        assert_eq!(Verdict::from_receipt(Established, Some(false)), Verdict::Disproven);
        assert_eq!(Verdict::from_receipt(Authorized, Some(true)), Verdict::Unknown);
    }
}
