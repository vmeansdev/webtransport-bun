//! What the peer sees of a stream let go of around its session's end
//! (docs/SPEC.md, "Streams at session end").

use super::open_reply_tests::{bounded, session_with_one_of_each};
use crate::error::WtCode;
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

async fn silent(what: &str, event: impl Future) {
    let waited = tokio::time::timeout(Duration::from_millis(150), event).await;
    assert!(waited.is_err(), "{what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_released_after_its_session_is_silent_until_the_connection_is_gone() {
    let session = session_with_one_of_each().await;
    let client = &session.client;
    let send = bounded("uni", client.create_uni_stream()).await.unwrap();
    let bidi = bounded("bidi", client.create_bidi_stream()).await.unwrap();
    bounded("uni write", send.write_bytes(b"u".to_vec()))
        .await
        .unwrap();
    bounded("bidi write", bidi.write_bytes(b"b".to_vec()))
        .await
        .unwrap();
    let mut uni_in = bounded("uni in", session.server.accept_uni())
        .await
        .unwrap();
    let (bidi_out, mut bidi_in) = bounded("bidi in", session.server.accept_bi())
        .await
        .unwrap();
    let mut byte = [0u8; 1];
    bounded("uni byte", uni_in.read(&mut byte)).await.unwrap();
    bounded("bidi byte", bidi_in.read(&mut byte)).await.unwrap();

    let lifecycle = &client.client_metrics.stream_budget.lifecycle;
    lifecycle.close();
    send.reset(7);
    send.dispose();
    bidi.stop_sending(7).unwrap();
    bidi.reset(7).unwrap();
    // Let go of twice, by the application and then by its garbage collector.
    bidi.dispose();
    drop((send, bidi));
    silent("nothing ends the uni half", uni_in.read(&mut byte)).await;
    silent("nothing ends the bidi half", bidi_in.read(&mut byte)).await;
    silent("nothing stops the peer", bidi_out.quic_stream().stopped()).await;
    let active = &client.client_metrics.streams_active;
    assert_eq!(active.load(Ordering::Acquire), 2, "both are still held");

    lifecycle.mark_connection_gone();
    bounded("both slots come back", async {
        while active.load(Ordering::Acquire) != 0 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_that_saw_the_session_gone_silences_the_stream_before_the_close_arrives() {
    let session = session_with_one_of_each().await;
    let bidi = bounded("bidi", session.client.create_bidi_stream())
        .await
        .unwrap();
    bounded("write", bidi.write_bytes(b"b".to_vec()))
        .await
        .unwrap();
    let (mut out, mut incoming) = bounded("accept", session.server.accept_bi()).await.unwrap();
    let mut byte = [0u8; 1];
    bounded("byte", incoming.read(&mut byte)).await.unwrap();
    out.quic_stream_mut()
        .reset(crate::stream_fault::WT_SESSION_GONE.into())
        .unwrap();
    let ended = bounded("read", bidi.read_inner()).await.err().unwrap();
    assert_eq!(ended.code, WtCode::ESessionClosed);
    bidi.reset(0).unwrap();
    bidi.dispose();
    silent("nothing overtakes the close", incoming.read(&mut byte)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_released_in_a_live_session_ends_at_once() {
    let session = session_with_one_of_each().await;
    let send = bounded("uni", session.client.create_uni_stream())
        .await
        .unwrap();
    bounded("write", send.write_bytes(b"u".to_vec()))
        .await
        .unwrap();
    let mut incoming = bounded("accept", session.server.accept_uni())
        .await
        .unwrap();
    send.dispose();
    let mut bytes = [0u8; 8];
    let read = bounded("byte", incoming.read(&mut bytes)).await.unwrap();
    assert_eq!(read, Some(1), "a resolved write is delivered");
    let end = bounded("end", incoming.read(&mut bytes)).await.unwrap();
    assert_eq!(end, None, "and then the stream finishes");
}

/// A write still on its way when the stream is let go of learns what ended it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_after_the_release_says_whether_the_session_or_a_reset_ended_it() {
    for session_ends in [true, false] {
        let session = session_with_one_of_each().await;
        let client = &session.client;
        let send = bounded("uni", client.create_uni_stream()).await.unwrap();
        let bidi = bounded("bidi", client.create_bidi_stream()).await.unwrap();
        if session_ends {
            let lifecycle = &client.client_metrics.stream_budget.lifecycle;
            lifecycle.close();
            lifecycle.mark_connection_gone();
        } else {
            send.reset(7);
            bidi.reset(7).unwrap();
        }
        send.dispose();
        bidi.dispose();
        let expected = if session_ends {
            "E_SESSION_CLOSED"
        } else {
            "E_STREAM_RESET"
        };
        let uni = bounded("uni write", send.write_bytes(b"u".to_vec())).await;
        assert_eq!(uni.unwrap_err().to_string(), expected, "uni");
        let two_way = bounded("bidi write", bidi.write_bytes(b"b".to_vec())).await;
        assert_eq!(two_way.unwrap_err().to_string(), expected, "bidi");
    }
}
