use quinn_proto::{Dir, Side, StreamId};

use super::{ConnectOrigin, Primary, PrimaryConnect};

fn sid(index: u64) -> StreamId {
    StreamId::new(Side::Client, Dir::Bi, index)
}

fn opened(index: u64) -> PrimaryConnect {
    PrimaryConnect {
        stream: sid(index),
        origin: ConnectOrigin::SelfOpened,
    }
}

#[test]
fn opening_records_our_connect_without_changing_the_lifecycle_stage() {
    let mut primary = Primary::Unopened;
    primary.open(sid(0));
    assert_eq!(primary, Primary::Pending(opened(0)));

    primary.open(sid(1));
    assert_eq!(primary, Primary::Pending(opened(1)));

    let mut live = Primary::live_accepted(sid(0));
    live.open(sid(2));
    assert_eq!(live, Primary::Live(opened(2)));

    for established in [false, true] {
        let mut closed = Primary::Closed {
            connect: None,
            established,
        };
        closed.open(sid(3));
        assert_eq!(
            closed,
            Primary::Closed {
                connect: Some(opened(3)),
                established,
            }
        );
    }
}

#[test]
fn establishing_only_promotes_a_pending_connect() {
    let mut pending = Primary::pending_opened(sid(0));
    pending.establish();
    assert_eq!(pending, Primary::live_opened(sid(0)));

    let mut closed = Primary::Closed {
        connect: Some(opened(0)),
        established: false,
    };
    closed.establish();
    assert_eq!(
        closed,
        Primary::Closed {
            connect: Some(opened(0)),
            established: true,
        },
        "a 2xx after teardown is remembered but does not revive the session"
    );

    for mut unchanged in [Primary::Unopened, Primary::live_accepted(sid(0))] {
        let before = unchanged;
        unchanged.establish();
        assert_eq!(unchanged, before);
    }
}
