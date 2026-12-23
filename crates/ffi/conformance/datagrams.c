/* Datagrams, one and many, with and without waiting. */
#include "harness.h"

static const wt_bytes *three(void) {
    static wt_bytes items[3];
    items[0] = str("one");
    items[1] = str("");
    items[2] = str("three");
    return items;
}

/* Loopback loses nothing, but may split a batch over several reads. */
static void read_three(wt_cq cq, wt_session session, int try_first) {
    static const char *const wanted[] = {"one", "", "three"};
    size_t got = 0;
    while (got < 3) {
        wt_buf *buf = NULL;
        if (!try_first || wt_session_try_read_datagrams(session, 3, &buf) == WT_E_WOULD_BLOCK) {
            CHECK(buf == NULL);
            OK(wt_session_read_datagrams(session, cq, 3, 9, NULL));
            buf = done_with(cq, 9, WT_OK, WT_RESULT_BUFFER).buf;
        }
        size_t bytes = 0;
        for (size_t i = 0; i < wt_buf_count(buf); i++, got++) {
            CHECK(got < 3 && same(buf, i, wanted[got]));
            bytes += strlen(wanted[got]);
        }
        CHECK(wt_buf_size(buf) == bytes);
        wt_buf_release(buf);
    }
}

static void both_ways(void) {
    pair p;
    size_t sent = 99;
    wt_buf *buf = NULL;
    establish(&p);
    EXPECT(wt_session_try_read_datagrams(p.peer, 8, &buf), WT_E_WOULD_BLOCK);
    CHECK(buf == NULL);
    OK(wt_session_try_send_datagrams(p.client, three(), 3, &sent));
    CHECK(sent == 3);
    read_three(p.cq, p.peer, 0);
    OK(wt_session_send_datagrams(p.peer, p.cq, three(), 3, 1, NULL));
    CHECK(done_with(p.cq, 1, WT_OK, WT_RESULT_NONE).count == 3);
    read_three(p.cq, p.client, 1);
    teardown(&p);
}

static void refused_batches(void) {
    pair p;
    size_t sent;
    static uint8_t big[4096];
    const wt_bytes items[2] = {str("fits"), {big, sizeof big}};
    const wt_bytes broken = {NULL, 4};
    establish(&p);
    EXPECT(wt_session_try_send_datagrams(p.client, three(), 0, &sent), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_session_try_send_datagrams(p.client, NULL, 3, &sent), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_session_try_send_datagrams(p.client, &broken, 1, &sent), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_session_try_send_datagrams(p.client, items, 257, &sent), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_session_read_datagrams(p.client, p.cq, 0, 1, NULL), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_session_try_send_datagrams(p.client, items, 2, &sent), WT_E_QUEUE_FULL);
    CHECK(sent == 1);
    OK(wt_session_send_datagrams(p.client, p.cq, items, 2, 1, NULL));
    CHECK(done_with(p.cq, 1, WT_E_QUEUE_FULL, WT_RESULT_NONE).count == 1);
    teardown(&p);
}

static void after_the_close(void) {
    pair p;
    size_t sent;
    wt_buf *buf = NULL;
    establish(&p);
    OK(wt_session_read_datagrams(p.client, p.cq, 1, 1, NULL));
    OK(wt_session_close(p.client, 0, NULL, 0));
    done_with(p.cq, 1, WT_OK, WT_RESULT_END);
    EXPECT(wt_session_try_send_datagrams(p.client, three(), 1, &sent), WT_E_SESSION_CLOSED);
    EXPECT(wt_session_try_read_datagrams(p.client, 1, &buf), WT_E_SESSION_CLOSED);
    OK(wt_session_send_datagrams(p.client, p.cq, three(), 1, 2, NULL));
    done_with(p.cq, 2, WT_E_SESSION_CLOSED, WT_RESULT_NONE);
    teardown(&p);
}

/* A held buffer keeps its bytes when the session, queue and engine are gone. */
static void buffers_outlive_everything(void) {
    pair p;
    establish(&p);
    OK(wt_session_send_datagrams(p.client, p.cq, three(), 1, 1, NULL));
    done_with(p.cq, 1, WT_OK, WT_RESULT_NONE);
    OK(wt_session_read_datagrams(p.peer, p.cq, 1, 2, NULL));
    wt_buf *buf = done_with(p.cq, 2, WT_OK, WT_RESULT_BUFFER).buf;
    teardown(&p);
    uint8_t copy[3];
    EXPECT(wt_buf_copy(buf, copy, 2), WT_E_INVALID_ARGUMENT);
    OK(wt_buf_copy(buf, copy, 3));
    CHECK(memcmp(copy, "one", 3) == 0 && same(buf, 0, "one"));
    CHECK(wt_buf_item(buf, 1, NULL) == NULL);
    wt_buf_release(buf);
}

void test_datagrams(void) {
    both_ways();
    refused_batches();
    after_the_close();
    buffers_outlive_everything();
}
