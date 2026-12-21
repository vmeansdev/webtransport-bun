use super::FrameBuf;

#[test]
fn consumed_bytes_are_never_read_again() {
    let mut buf = FrameBuf::from(vec![1, 2, 3, 4, 5]);
    buf.consume(2);
    assert_eq!(buf, [3, 4, 5]);
    buf.extend_from_slice(&[6]);
    assert_eq!(buf, [3, 4, 5, 6]);
    buf.consume(4);
    assert!(buf.is_empty());
    assert_eq!(buf.held(), 0, "a fully consumed buffer is emptied");
}

#[test]
fn the_consumed_prefix_is_compacted_before_it_outgrows_the_rest() {
    let mut buf = FrameBuf::from((0..100).collect::<Vec<u8>>());
    let mut moved_past = 0;
    for _ in 0..99 {
        buf.consume(1);
        // Never more garbage than live bytes (plus the one just consumed).
        assert!(buf.held() - buf.len() <= buf.len() + 1);
        moved_past += 1;
        assert_eq!(buf.first().copied(), Some(moved_past));
    }
    assert_eq!(buf, [99]);
}

#[test]
fn taking_the_unread_bytes_leaves_out_the_consumed_ones() {
    let mut buf = FrameBuf::from(vec![1, 2, 3, 4, 5]);
    buf.consume(1);
    assert_eq!(buf.take_unread(), [2, 3, 4, 5]);
    assert!(buf.is_empty() && buf.held() == 0);
    buf.extend_from_slice(&[9]);
    assert_eq!(buf, [9], "the buffer is reusable after a take");
}
