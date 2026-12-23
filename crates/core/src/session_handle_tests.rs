//! A client and a server session over one real connection, through the type
//! both sides share.

use super::{Session, Stream};
use crate::client::{ClientConfig, ClientTrust};
use crate::engine::Engine;
use crate::error::{PeerCause, WtCode};
use crate::server::{Server, ServerEvents};
use crate::server_config::ServerConfig;
use crate::server_tls::ResolverConfig;
use crate::session_registry::ClosedWith;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("{what} took too long"))
}

fn loopback() -> ServerConfig {
    let tls = ResolverConfig {
        self_signed: true,
        ..ResolverConfig::default()
    };
    ServerConfig::new("127.0.0.1".to_owned(), 0, tls)
}

struct Pair {
    engine: Engine,
    server: Arc<Server>,
    client: Session,
    accepted: Session,
}

async fn pair(limits: impl Fn(&mut crate::limits::Limits)) -> Pair {
    let engine = Engine::new();
    let (requests, mut asked) = mpsc::channel(4);
    let mut config = loopback();
    limits(&mut config.limits);
    let events = ServerEvents {
        requests: Some(requests),
        ..ServerEvents::default()
    };
    let (server, port) = Server::start(engine.state(), config, events).expect("starts");
    let mut wanted = ClientConfig {
        trust: ClientTrust::Insecure,
        ..ClientConfig::default()
    };
    limits(&mut wanted.limits);
    let url = format!("https://127.0.0.1:{port}/");
    let connect = Session::connect(engine.state(), url, wanted, None);
    let answer = async {
        let request = asked.recv().await.expect("a request");
        Session::accept(engine.state(), request).await
    };
    let (client, accepted) = soon(
        "the session",
        Box::pin(async { tokio::join!(connect, answer) }),
    )
    .await;
    Pair {
        client: client.expect("connected"),
        accepted: accepted.expect("accepted"),
        server,
        engine,
    }
}

impl Pair {
    /// The same check from each side.
    fn both_ways(&self) -> [(&Session, &Session); 2] {
        [
            (&self.client, &self.accepted),
            (&self.accepted, &self.client),
        ]
    }

    async fn end(self) {
        let Self {
            engine,
            server,
            client,
            accepted,
        } = self;
        drop((client, accepted));
        soon("the server's close", server.close())
            .await
            .expect("closes");
        soon("the shutdown", engine.shutdown(Duration::from_secs(5)))
            .await
            .expect("shuts down");
    }
}

async fn read_all(stream: &Stream) -> Result<Vec<u8>, crate::error::WtError> {
    let mut all = Vec::new();
    while let Some(chunks) = soon("a read", stream.read(65_536)?).await? {
        all.extend(chunks.to_contiguous());
    }
    Ok(all)
}

async fn queued_bytes_reach(session: &Session, want: u64) {
    soon("the queued bytes", async {
        while session.metrics_snapshot().queued_bytes != want {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_first_close_counts_on_both_sides() {
    for client_closes in [true, false] {
        let pair = pair(|_| {}).await;
        let (from, to) = if client_closes {
            (&pair.client, &pair.accepted)
        } else {
            (&pair.accepted, &pair.client)
        };
        from.close(77, "enough");
        from.close(78, "too late");
        for (side, session) in [("closing", from), ("peer", to)] {
            let with = soon("the close", session.closed()).await;
            let told = (with.code, with.reason.as_deref());
            assert_eq!(told, (Some(77), Some("enough")), "{side}, {client_closes}");
        }
        pair.end().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn datagrams_go_both_ways_and_hold_their_budget_until_dropped() {
    let pair = pair(|_| {}).await;
    for (from, to) in pair.both_ways() {
        assert!(from.max_datagram_size() >= 1000);
        from.try_send_datagram(b"one").expect("sent");
        soon("a send", from.send_datagram(b"two"))
            .await
            .expect("sent");
        let batch = soon("a batch", from.send_datagrams(&[b"three", b"fours"])).await;
        assert_eq!((batch.sent, batch.code), (2, None));

        let mut held = Vec::new();
        while held.len() < 4 {
            let more = soon("a read", to.read_datagrams(256)).await;
            held.extend(more.expect("open"));
        }
        let mut got: Vec<&[u8]> = held.iter().map(AsRef::as_ref).collect();
        got.sort_unstable();
        assert_eq!(got, [b"fours".as_slice(), b"one", b"three", b"two"]);
        assert_eq!(to.metrics_snapshot().queued_bytes, 16);
        held.pop();
        assert!(to.metrics_snapshot().queued_bytes < 16);
        drop(held);
        queued_bytes_reach(to, 0).await;
    }
    pair.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_read_loses_no_datagram() {
    let pair = pair(|_| {}).await;
    for (from, to) in pair.both_ways() {
        let abandoned = tokio::time::timeout(Duration::from_millis(20), to.read_datagrams(8)).await;
        assert!(abandoned.is_err(), "nothing was sent yet");
        from.try_send_datagram(b"kept").expect("sent");
        let got = soon("a read", to.read_datagrams(8)).await.expect("open");
        assert_eq!(got[0].as_ref(), b"kept");
    }
    pair.end().await;
}

/// Whichever side reads, and on a stream it opened or was given.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dropped_stream_read_loses_nothing_and_chunks_hold_their_budget() {
    let pair = pair(|_| {}).await;
    for (from, to) in pair.both_ways() {
        let out = soon("an open", from.open_bidi(1000)).await.expect("opens");
        soon("a write", out.write(b"first".to_vec()).expect("sends"))
            .await
            .expect("written");
        let seen = soon("the stream", to.accept_bidi())
            .await
            .expect("accepts")
            .expect("open");
        let first = soon("a read", seen.read(64).expect("receives")).await;
        let first = first.expect("reads").expect("open");
        for _ in 0..2 {
            let dropped = seen.read(64).expect("receives");
            let dropped = tokio::time::timeout(Duration::from_millis(20), dropped).await;
            assert!(dropped.is_err(), "nothing was sent yet");
        }
        soon("a write", out.write(b"second".to_vec()).expect("sends"))
            .await
            .expect("written");
        let second = soon("a read", seen.read(64).expect("receives")).await;
        let second = second.expect("reads").expect("open");
        assert_eq!(first.to_contiguous(), b"first"[..]);
        assert_eq!(second.to_contiguous(), b"second"[..]);
        queued_bytes_reach(to, 11).await;
        drop(first);
        queued_bytes_reach(to, 6).await;
        drop(second);
        queued_bytes_reach(to, 0).await;

        // A stop reaches the peer although a dropped read has the stream.
        let dropped = seen.read(64).expect("receives");
        let dropped = tokio::time::timeout(Duration::from_millis(20), dropped).await;
        assert!(dropped.is_err(), "nothing was sent yet");
        seen.stop_sending(9).expect("receives");
        let stopped = soon("the stop", async {
            loop {
                if let Err(error) = out.write(vec![0; 1000]).expect("sends").await {
                    break error;
                }
            }
        })
        .await;
        assert_eq!(stopped.peer, Some(PeerCause::Stopped(9)));
    }
    pair.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_gives_no_more_than_was_asked_and_the_next_has_the_rest() {
    let pair = pair(|_| {}).await;
    let sent: Vec<u8> = (0..200_000u32).map(|at| (at % 251) as u8).collect();
    for (from, to) in pair.both_ways() {
        let out = soon("an open", from.open_bidi(1000)).await.expect("opens");
        soon("a write", out.write(sent.clone()).expect("sends"))
            .await
            .expect("written");
        let seen = soon("the stream", to.accept_bidi())
            .await
            .expect("accepts")
            .expect("open");
        let mut got = Vec::new();
        for limit in [1, 2, 700, 65_537].into_iter().cycle() {
            let read = soon("a read", seen.read(limit).expect("receives")).await;
            let bytes = read.expect("reads").expect("open").to_contiguous();
            assert!(!bytes.is_empty() && bytes.len() <= limit as usize);
            got.extend(bytes);
            if got.len() == sent.len() {
                break;
            }
        }
        assert_eq!(got, sent);
        // Stopping gives up what a read left.
        soon("a write", out.write(b"last".to_vec()).expect("sends"))
            .await
            .expect("written");
        let read = soon("a read", seen.read(1).expect("receives")).await;
        assert_eq!(read.expect("reads").expect("open").to_contiguous(), b"l");
        seen.stop_sending(0).expect("receives");
        queued_bytes_reach(to, 0).await;
    }
    pair.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_of_every_direction_carry_their_bytes_and_fin() {
    let pair = pair(|_| {}).await;
    let sent = vec![7u8; 300_000];
    for (from, to) in pair.both_ways() {
        let out = soon("an open", from.open_bidi(1000)).await.expect("opens");
        assert!(out.can_send() && out.can_receive());
        let echo = async {
            let stream = to.accept_bidi().await.expect("accepts").expect("open");
            let all = read_all(&stream).await.expect("reads");
            stream.write(all).expect("sends").await.expect("written");
            stream.finish().expect("sends").await.expect("finished");
        };
        let ask = async {
            out.write(sent.clone())
                .expect("sends")
                .await
                .expect("written");
            out.finish().expect("sends").await.expect("finished");
            read_all(&out).await.expect("reads")
        };
        let (back, ()) = soon("the echo", Box::pin(async { tokio::join!(ask, echo) })).await;
        assert!(back == sent);

        let out = soon("an open", from.open_uni(1000)).await.expect("opens");
        assert!(out.can_send() && !out.can_receive());
        let refused = out.read(1).err().expect("one way");
        assert_eq!(refused.code, WtCode::EInvalidArgument);
        out.write(b"uni".to_vec())
            .expect("sends")
            .await
            .expect("written");
        let finished = out.finish().expect("sends");
        let got = async {
            let stream = to.accept_uni().await.expect("accepts").expect("open");
            assert!(!stream.can_send() && stream.can_receive());
            assert!(stream.finish().is_err() && stream.reset(1).is_err());
            read_all(&stream).await.expect("reads")
        };
        let (finished, got) =
            soon("the uni", Box::pin(async { tokio::join!(finished, got) })).await;
        finished.expect("finished");
        assert_eq!(got, b"uni");
    }
    pair.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn letting_go_of_a_stream_resets_and_stops_it_but_a_finish_stands() {
    let pair = pair(|_| {}).await;
    for (from, to) in pair.both_ways() {
        let out = soon("an open", from.open_bidi(1000)).await.expect("opens");
        soon("a write", out.write(b"part".to_vec()).expect("sends"))
            .await
            .expect("written");
        let seen = soon("the stream", to.accept_bidi())
            .await
            .expect("accepts")
            .expect("open");
        drop(out);
        let cut = read_all(&seen).await.expect_err("reset, not a FIN");
        assert_eq!(cut.peer, Some(PeerCause::Reset(0)));
        let stopped = soon("the stop", async {
            loop {
                if let Err(error) = seen.write(vec![0; 1000]).expect("sends").await {
                    break error;
                }
            }
        })
        .await;
        assert_eq!(stopped.peer, Some(PeerCause::Stopped(0)));

        let out = soon("an open", from.open_uni(1000)).await.expect("opens");
        soon("a write", out.write(b"whole".to_vec()).expect("sends"))
            .await
            .expect("written");
        let finish = out.finish().expect("sends");
        drop(out);
        let whole = async {
            let stream = to.accept_uni().await.expect("accepts").expect("open");
            read_all(&stream).await
        };
        let (finished, whole) =
            soon("the whole", Box::pin(async { tokio::join!(finish, whole) })).await;
        finished.expect("acknowledged");
        assert_eq!(whole.expect("a FIN"), b"whole");
    }
    pair.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_side_learns_what_the_session_closed_with() {
    for from_client in [true, false] {
        let pair = pair(|_| {}).await;
        let [first, second] = pair.both_ways();
        let (closing, told) = if from_client { first } else { second };
        let pending = (told.closed(), told.read_datagrams(1), told.accept_uni());
        closing.close(7, "done");
        let closed = soon("the close", pending.0).await;
        let want = ClosedWith {
            code: Some(7),
            reason: Some("done".to_owned()),
        };
        assert_eq!(closed, want, "from_client={from_client}");
        assert!(soon("the read", pending.1).await.is_none());
        assert!(soon("the accept", pending.2).await.expect("ends").is_none());
        soon("the own close", closing.closed()).await;
        assert!(told.is_closed() && closing.is_closed());
        assert_eq!(told.max_datagram_size(), 0);
        pair.end().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_a_session_closes_it_with_code_zero() {
    let Pair {
        engine,
        server,
        client,
        accepted,
    } = pair(|_| {}).await;
    let (pending, closed) = (accepted.read_datagrams(1), client.closed());
    drop(accepted);
    assert!(soon("the read", pending).await.is_none());
    assert_eq!(soon("the close", closed).await.code, Some(0));
    drop(client);
    soon("the server's close", server.close())
        .await
        .expect("closes");
    soon("the shutdown", engine.shutdown(Duration::from_secs(5)))
        .await
        .expect("shuts down");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_accepted_for_nobody_closes() {
    let engine = Engine::new();
    let (requests, mut asked) = mpsc::channel(4);
    let events = ServerEvents {
        requests: Some(requests),
        ..ServerEvents::default()
    };
    let (server, port) = Server::start(engine.state(), loopback(), events).expect("starts");
    let config = ClientConfig {
        trust: ClientTrust::Insecure,
        ..ClientConfig::default()
    };
    let url = format!("https://127.0.0.1:{port}/");
    let connect = tokio::spawn(Session::connect(engine.state(), url, config, None));
    let request = soon("the request", asked.recv()).await.expect("asked");
    drop(Session::accept(engine.state(), request));
    let client = soon("the connect", connect).await.expect("no panic");
    let closed = client.expect("accepted").closed();
    assert_eq!(soon("the close", closed).await.code, Some(0));
    soon("the server's close", server.close())
        .await
        .expect("closes");
    soon("the shutdown", engine.shutdown(Duration::from_secs(5)))
        .await
        .expect("shuts down");
}
