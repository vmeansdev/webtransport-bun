//! Internal load probes span arbitrary QUIC chunks. Only the stop probe
//! deliberately keeps its send half open while awaiting STOP_SENDING.
use crate::error::{WtError, WtResult};
use crate::payload_buffer::PayloadBuffer;
use std::future::Future;
use std::time::Duration;

pub(super) async fn request<F>(mut read: impl FnMut() -> F, uni: bool) -> WtResult<Vec<u8>>
where
    F: Future<Output = WtResult<Option<Option<PayloadBuffer>>>>,
{
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = read().await?.flatten() {
            if bytes.len() + chunk.as_ref().len() > 128 {
                return Err(WtError::exact("E_LIMIT_EXCEEDED: probe payload"));
            }
            bytes.extend_from_slice(chunk.as_ref());
            if uni && bytes.starts_with(b"probe:uni-stop:") {
                break;
            }
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| WtError::exact("E_BACKPRESSURE_TIMEOUT: probe payload"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    #[tokio::test]
    async fn echo_waits_for_fin_but_stop_does_not_need_it() {
        for (pieces, expected) in [
            (vec!["probe:uni-", "echo:", "42", ""], "probe:uni-echo:42"),
            (
                vec!["probe:uni-", "stop:", "must not read"],
                "probe:uni-stop:",
            ),
        ] {
            let mut chunks = pieces.into_iter();
            let result = request(
                || {
                    let piece = chunks.next().expect("read past end of probe");
                    ready(Ok(Some(
                        (!piece.is_empty()).then(|| piece.as_bytes().to_vec().into()),
                    )))
                },
                true,
            )
            .await
            .unwrap();
            assert_eq!(result, expected.as_bytes());
            assert_eq!(
                chunks.next(),
                expected.ends_with("stop:").then_some("must not read")
            );
        }
    }

    #[tokio::test]
    async fn fragmented_request_has_one_total_limit() {
        for length in [128, 129] {
            let mut chunks = [vec![1; 64], vec![2; length - 64]].into_iter();
            let result = request(|| ready(Ok(Some(chunks.next().map(Into::into)))), false).await;
            if length == 128 {
                assert_eq!(result.unwrap(), [vec![1; 64], vec![2; 64]].concat());
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "E_LIMIT_EXCEEDED: probe payload"
                );
            }
        }
    }
}
