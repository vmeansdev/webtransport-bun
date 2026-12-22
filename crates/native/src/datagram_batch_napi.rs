//! What a batched datagram send resolves with.

use crate::datagram_batch::BatchOutcome;
use napi_derive::napi;

/// Outcome of one batched send, with **prefix** semantics: `sent = k` means
/// elements `0..k` went out, in order; `code` (when present) is why element `k`
/// failed; elements after `k` were never attempted. `sent == input.len()` with
/// no `code` is full success.
///
/// It is a resolved value rather than a rejection because a rejected async
/// N-API call leaks a strong self-reference on its handle under Bun. It is a
/// single counter rather than a per-element array because the array would put
/// an N-sized allocation and an N-sized crossing back into the return path —
/// the exact cost batching exists to remove. At N=1 it degenerates to today's
/// single-datagram behavior: `{sent: 1}` is a resolve, `{sent: 0, code}` a
/// throw.
#[napi(object)]
pub struct DatagramBatchResult {
    pub sent: u32,
    pub code: Option<String>,
}

impl From<BatchOutcome> for DatagramBatchResult {
    fn from(outcome: BatchOutcome) -> Self {
        Self {
            sent: outcome.sent,
            code: outcome.code,
        }
    }
}
