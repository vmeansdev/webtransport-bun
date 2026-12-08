//! ClientBidiStreamHandle read paths, delegating to the shared single/batch reads.

use super::read_single::{self, ReadCtx};
use super::*;
use napi::Result;

impl ClientBidiStreamHandle {
    fn read_ctx(&self) -> ReadCtx<'_> {
        ReadCtx {
            direct: DirectReadCtx {
                ownership: &self.read_ownership,
                deferred_recv: &self.deferred_recv,
                budget: &self.budget,
                deferred_budget: &self.deferred_budget,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
                deferred_terminal: &self.deferred_terminal,
                direct_bytes_consumed: &self.direct_bytes_consumed,
            },
            bridge: BridgeReadCtx {
                read_rx: &self.read_rx,
                read_error_slot: self.read_error_slot.as_ref(),
                deferred_read_error_slot: &self.deferred_read_error_slot,
                read_abort: &self.read_abort,
                read_aborted: &self.read_aborted,
            },
        }
    }

    pub(super) async fn read_deferred_direct(
        &self,
    ) -> Result<Option<Option<crate::payload_buffer::PayloadBuffer>>> {
        read_single::read_deferred_direct(&self.read_ctx().direct).await
    }

    pub(super) async fn feed_read_group_inner(
        &self,
        group_id: u32,
        key: u32,
        max_bytes: u32,
    ) -> Option<String> {
        read_single::feed_read_group(
            group_id,
            key,
            max_bytes,
            || self.read_inner(),
            |max_bytes| self.read_batch_inner(max_bytes),
        )
        .await
    }

    pub(super) async fn read_batch_inner(&self, max_bytes: u32) -> Result<Option<CoalescedChunks>> {
        read_single::read_batch(
            self.read_ctx(),
            max_bytes,
            self.ensure_deferred_read_bridge(),
        )
        .await
    }

    pub(crate) async fn read_inner(&self) -> Result<Option<crate::payload_buffer::PayloadBuffer>> {
        read_single::read_single(self.read_ctx(), self.ensure_deferred_read_bridge()).await
    }
}
