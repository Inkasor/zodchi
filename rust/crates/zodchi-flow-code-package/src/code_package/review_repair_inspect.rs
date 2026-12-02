//! Saved publication evidence of a repair episode, shared by the pin and commit owners: state and proof only.

use crate::code_package::review_repair_episode::RrReceiptId;
use serde_json::Value;
use zodchi_core::util::GatewayError;

pub(in crate::code_package) struct RrPublicationProof {
    pub(in crate::code_package) intent: RrReceiptId,
    pub(in crate::code_package) receipt: Value,
}

pub(in crate::code_package) enum RrPublication {
    Missing,
    IntentOnly {
        intent: RrReceiptId,
        index_planned: bool,
        expected: Option<Value>,
    },
    Published(RrPublicationProof),
    Complete {
        publication: RrPublicationProof,
        done: RrReceiptId,
    },
    Conflict(GatewayError),
}

#[cfg(test)]
#[path = "review_repair_inspect_tests.rs"]
mod tests;
