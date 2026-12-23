//! Feeding a stream's reads to a read group.

use super::CoalescedChunks;
use crate::error::{WtError, WtResult};
use bytes::Bytes;
use std::future::Future;

pub(super) async fn feed_read_group<R, RF, B, BF>(
    group_id: u32,
    key: u32,
    max_bytes: u32,
    read: R,
    read_batch: B,
) -> WtResult<()>
where
    R: Fn() -> RF,
    RF: Future<Output = WtResult<Option<Bytes>>>,
    B: Fn(u32) -> BF,
    BF: Future<Output = WtResult<Option<CoalescedChunks>>>,
{
    let Some(group) = crate::read_group::lookup_group(group_id) else {
        return Err(WtError::exact("E_INVALID_ARGUMENT: unknown read group"));
    };
    let (read, read_batch) = (&read, &read_batch);
    crate::read_group::run_feeder(group, key, || async move {
        use crate::read_group::FeedChunk;
        if max_bytes == 0 {
            Ok(read().await?.map(FeedChunk::Single))
        } else {
            Ok(read_batch(max_bytes).await?.map(FeedChunk::Batch))
        }
    })
    .await
}
