//! BidiStream read paths, delegating to the shared single/batch reads.

use super::read_single::{self, ReadHandle};
use super::*;
use crate::error::WtResult;

impl ReadHandle for BidiStreamCore {
    fn direct_ctx(&self) -> DirectReadCtx<'_> {
        DirectReadCtx {
            ownership: &self.read_ownership,
            deferred_recv: &self.deferred_recv,
            budget: &self.budget,
            read_abort: &self.read_abort,
            read_aborted: &self.read_aborted,
            stop_code: &self.read_stop_code,
            deferred_terminal: &self.deferred_terminal,
            direct_bytes_consumed: &self.direct_bytes_consumed,
        }
    }

    fn bridge_ctx(&self) -> BridgeReadCtx<'_> {
        BridgeReadCtx {
            read_rx: &self.read_rx,
            deferred_read_error_slot: &self.deferred_read_error_slot,
            read_abort: &self.read_abort,
            read_aborted: &self.read_aborted,
        }
    }

    fn ensure_bridge(&self) -> impl std::future::Future<Output = WtResult<()>> + Send {
        self.ensure_deferred_read_bridge()
    }

    fn read_hold(&self) -> &ReadHold {
        &self.read_hold
    }

    fn session_over(&self) -> &SessionOver {
        &self.session_over
    }
}

impl BidiStreamCore {
    pub(super) fn read_bridge_slots(&self) -> ReadBridgeSlots<'_> {
        ReadBridgeSlots {
            read_rx: &self.read_rx,
            stop_tx: &self.stop_tx,
            error_slot: &self.deferred_read_error_slot,
            read_aborted: &self.read_aborted,
            stop_code: &self.read_stop_code,
        }
    }

    pub(super) async fn read_deferred_direct(&self) -> WtResult<Option<Option<bytes::Bytes>>> {
        read_single::read_deferred_direct(self).await
    }

    pub async fn feed_read_group_inner(
        &self,
        group_id: u32,
        key: u32,
        max_bytes: u32,
    ) -> WtResult<()> {
        read_feed::feed_read_group(
            group_id,
            key,
            max_bytes,
            || self.read_inner(),
            |max_bytes| self.read_batch_inner(max_bytes),
        )
        .await
    }

    pub async fn read_batch_inner(&self, max_bytes: u32) -> WtResult<Option<CoalescedChunks>> {
        let result = read_single::read_batch(self, max_bytes).await;
        if read_ended_receive_half(&result) {
            self.watch_idle_send_half();
        }
        result
    }

    /// [`Self::read_batch_inner`] whose chunks own their reservation.
    pub(crate) async fn read_batch_owned(
        &self,
        max_bytes: u32,
    ) -> WtResult<Option<CoalescedChunks>> {
        let result = read_single::read_batch_owned(self, max_bytes).await;
        if read_ended_receive_half(&result) {
            self.watch_idle_send_half();
        }
        result
    }

    pub async fn read_inner(&self) -> WtResult<Option<bytes::Bytes>> {
        let result = read_single::read_single(self).await;
        if read_ended_receive_half(&result) {
            self.watch_idle_send_half();
        }
        result
    }
}
