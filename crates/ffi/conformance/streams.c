/* Streams: order, ends, resets, one operation per direction, cancelling. */
#include "harness.h"

/* Reads to the peer's end into `to`, which has room for `capacity` bytes. */
static size_t read_all(wt_cq cq, wt_stream stream, uint8_t *to, size_t capacity) {
    size_t got = 0;
    for (;;) {
        OK(wt_stream_read(stream, cq, 65536, 5, NULL));
        wt_completion one = next(cq);
        CHECK(one.user_data == 5 && one.error.code == WT_OK);
        if (one.kind == WT_RESULT_END) {
            return got;
        }
        size_t size = wt_buf_size(one.buf);
        OK(wt_buf_copy(one.buf, to + got, capacity - got));
        got += size;
        wt_buf_release(one.buf);
    }
}

static void open_pair(pair *p, int bidi, wt_stream *near, wt_stream *far) {
    wt_op op;
    if (bidi) {
        OK(wt_session_open_bidi(p->client, p->cq, LIMIT_MS, 0, &op));
    } else {
        OK(wt_session_open_uni(p->client, p->cq, LIMIT_MS, 0, &op));
    }
    *near = done(p->cq, op, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_stream_write(*near, p->cq, TEXT("hello"), 1, NULL));
    done_with(p->cq, 1, WT_OK, WT_RESULT_NONE);
    if (bidi) {
        OK(wt_session_accept_bidi(p->peer, p->cq, 0, &op));
    } else {
        OK(wt_session_accept_uni(p->peer, p->cq, 0, &op));
    }
    *far = done(p->cq, op, WT_OK, WT_RESULT_HANDLE).handle;
}

static void echo(void) {
    pair p;
    wt_stream near;
    wt_stream far;
    uint8_t got[64];
    establish(&p);
    open_pair(&p, 1, &near, &far);
    CHECK(wt_stream_can_read(near) && wt_stream_can_write(near));
    OK(wt_stream_finish(near, p.cq, 2, NULL));
    done_with(p.cq, 2, WT_OK, WT_RESULT_NONE);
    CHECK(read_all(p.cq, far, got, sizeof got) == 5 && memcmp(got, "hello", 5) == 0);
    OK(wt_stream_write(far, p.cq, TEXT("back"), 3, NULL));
    done_with(p.cq, 3, WT_OK, WT_RESULT_NONE);
    OK(wt_stream_finish(far, p.cq, 4, NULL));
    done_with(p.cq, 4, WT_OK, WT_RESULT_NONE);
    CHECK(read_all(p.cq, near, got, sizeof got) == 4 && memcmp(got, "back", 4) == 0);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    teardown(&p);
}

/* More than any window or budget holds, so both sides have to wait. */
static void large_transfer(void) {
    enum { CHUNK = 256 * 1024, CHUNKS = 256 };
    pair p;
    wt_stream near;
    wt_stream far;
    uint8_t *chunk = malloc(CHUNK);
    size_t written = 0;
    size_t read = 0;
    /* The end and the finish, in either order. */
    int left = 2;
    CHECK(chunk != NULL);
    for (size_t i = 0; i < CHUNK; i++) {
        chunk[i] = (uint8_t)(i * 7);
    }
    establish(&p);
    open_pair(&p, 0, &near, &far);
    CHECK(!wt_stream_can_read(near) && !wt_stream_can_write(far));
    OK(wt_stream_write(near, p.cq, chunk, CHUNK, 1, NULL));
    OK(wt_stream_read(far, p.cq, 65536, 2, NULL));
    while (left > 0) {
        wt_completion one = next(p.cq);
        CHECK(one.error.code == WT_OK);
        if (one.user_data == 1) {
            if (++written < CHUNKS) {
                OK(wt_stream_write(near, p.cq, chunk, CHUNK, 1, NULL));
            } else {
                OK(wt_stream_finish(near, p.cq, 3, NULL));
            }
        } else if (one.user_data == 3 || one.kind == WT_RESULT_END) {
            left--;
        } else {
            for (size_t i = 0; i < wt_buf_count(one.buf); i++) {
                size_t len;
                const uint8_t *data = wt_buf_item(one.buf, i, &len);
                for (size_t j = 0; j < len; j++, read++) {
                    CHECK(data[j] == (read < 5 ? (uint8_t)"hello"[read]
                                               : (uint8_t)((read - 5) % CHUNK * 7)));
                }
            }
            wt_buf_release(one.buf);
            OK(wt_stream_read(far, p.cq, 65536, 2, NULL));
        }
    }
    CHECK(read == 5 + (size_t)CHUNK * CHUNKS);
    free(chunk);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    teardown(&p);
}

static void peer_codes(void) {
    pair p;
    wt_stream near;
    wt_stream far;
    wt_completion one;
    establish(&p);
    open_pair(&p, 1, &near, &far);
    OK(wt_stream_read(near, p.cq, 100, 1, NULL));
    OK(wt_stream_reset(far, 41));
    one = done_with(p.cq, 1, WT_E_STREAM_RESET, WT_RESULT_NONE);
    CHECK(one.error.flags & WT_ERROR_HAS_STREAM_CODE);
    CHECK(one.error.stream_code == 41);
    OK(wt_stream_stop_sending(far, 42));
    do {
        OK(wt_stream_write(near, p.cq, TEXT("more"), 2, NULL));
        one = next(p.cq);
    } while (one.error.code == WT_OK);
    EXPECT(one.error.code, WT_E_STOP_SENDING);
    CHECK(one.error.stream_code == 42);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    teardown(&p);
}

static void one_at_a_time(void) {
    pair p;
    wt_stream near;
    wt_stream far;
    wt_op reading;
    wt_op writing;
    uint8_t *big = calloc(1, 8 * 1024 * 1024);
    CHECK(big != NULL);
    establish(&p);
    open_pair(&p, 0, &near, &far);
    EXPECT(wt_stream_read(near, p.cq, 1, 0, NULL), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_stream_write(far, p.cq, TEXT("x"), 0, NULL), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_stream_read(far, p.cq, 0, 0, NULL), WT_E_INVALID_ARGUMENT);
    /* The peer reads nothing, so this cannot be queued whole. */
    OK(wt_stream_write(near, p.cq, big, 8 * 1024 * 1024, 1, &writing));
    EXPECT(wt_stream_write(near, p.cq, TEXT("x"), 2, NULL), WT_E_BUSY);
    EXPECT(wt_stream_finish(near, p.cq, 2, NULL), WT_E_BUSY);
    OK(wt_op_cancel(p.cq, writing));
    done(p.cq, writing, WT_E_CANCELLED, WT_RESULT_NONE);
    /* What the peer got is not the whole, and it must not look like it. */
    for (;;) {
        OK(wt_stream_read(far, p.cq, 65536, 3, &reading));
        wt_completion one = next(p.cq);
        CHECK(one.op == reading && one.kind != WT_RESULT_END);
        if (one.error.code != WT_OK) {
            EXPECT(one.error.code, WT_E_STREAM_RESET);
            break;
        }
        wt_buf_release(one.buf);
    }
    free(big);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    teardown(&p);
}

static void a_cancelled_read_loses_nothing(void) {
    pair p;
    wt_stream near;
    wt_stream far;
    wt_op reading;
    establish(&p);
    open_pair(&p, 1, &near, &far);
    OK(wt_stream_read(near, p.cq, 100, 1, &reading));
    EXPECT(wt_stream_read(near, p.cq, 100, 2, NULL), WT_E_BUSY);
    OK(wt_op_cancel(p.cq, reading));
    done(p.cq, reading, WT_E_CANCELLED, WT_RESULT_NONE);
    OK(wt_stream_write(far, p.cq, TEXT("kept"), 3, NULL));
    done_with(p.cq, 3, WT_OK, WT_RESULT_NONE);
    OK(wt_stream_read(near, p.cq, 100, 4, NULL));
    wt_buf *buf = done_with(p.cq, 4, WT_OK, WT_RESULT_BUFFER).buf;
    CHECK(same(buf, 0, "kept"));
    wt_buf_release(buf);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    teardown(&p);
}

/* Released without a finish, a stream is reset: no end the peer could trust. */
static void release_resets(void) {
    pair p;
    wt_stream near;
    wt_stream far;
    wt_completion one;
    establish(&p);
    open_pair(&p, 0, &near, &far);
    OK(wt_stream_release(near));
    do {
        OK(wt_stream_read(far, p.cq, 100, 1, NULL));
        one = next(p.cq);
        CHECK(one.kind != WT_RESULT_END);
        wt_buf_release(one.buf);
    } while (one.error.code == WT_OK);
    EXPECT(one.error.code, WT_E_STREAM_RESET);
    OK(wt_stream_release(far));
    teardown(&p);
}

static void open_waits_for_a_slot(void) {
    pair p;
    wt_server_config server;
    wt_client_config client;
    wt_limits limits;
    wt_op op;
    setup(&p);
    development(&server);
    insecure(&client);
    wt_limits_init(&limits);
    limits.max_streams_per_session_uni = 1;
    client.limits = &limits;
    p.server = listen_on(&p, &server);
    p.client = session_with(&p, p.server, &client, &p.peer);
    OK(wt_session_open_uni(p.client, p.cq, 0, 0, &op));
    wt_stream first = done(p.cq, op, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_session_open_uni(p.client, p.cq, 50, 1, NULL));
    done_with(p.cq, 1, WT_E_BACKPRESSURE_TIMEOUT, WT_RESULT_NONE);
    OK(wt_session_open_uni(p.client, p.cq, LIMIT_MS, 2, NULL));
    OK(wt_stream_release(first));
    OK(wt_stream_release(done_with(p.cq, 2, WT_OK, WT_RESULT_HANDLE).handle));
    teardown(&p);
}

void test_streams(void) {
    echo();
    large_transfer();
    peer_codes();
    one_at_a_time();
    a_cancelled_read_loses_nothing();
    release_resets();
    open_waits_for_a_slot();
}
