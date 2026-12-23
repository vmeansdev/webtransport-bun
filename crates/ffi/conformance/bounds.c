/* Limits, cancelling and repetition. */
#include "harness.h"

static wt_stream opened(pair *p) {
    OK(wt_session_open_uni(p->client, p->cq, LIMIT_MS, 1, NULL));
    return done_with(p->cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
}

static wt_stream accepted(pair *p) {
    OK(wt_session_accept_uni(p->peer, p->cq, 2, NULL));
    return done_with(p->cq, 2, WT_OK, WT_RESULT_HANDLE).handle;
}

static void short_streams(void) {
    pair p;
    establish(&p);
    for (size_t len = 0; len < 2; len++) {
        size_t got = 0;
        int left = 2;
        wt_stream near = opened(&p);
        if (len > 0) {
            OK(wt_stream_write(near, p.cq, TEXT("x"), 3, NULL));
            done_with(p.cq, 3, WT_OK, WT_RESULT_NONE);
        }
        wt_stream far = 0;
        OK(wt_stream_finish(near, p.cq, 4, NULL));
        OK(wt_session_accept_uni(p.peer, p.cq, 2, NULL));
        while (left > 0) {
            wt_completion one = next(p.cq);
            OK(one.error.code);
            if (one.user_data == 4 || one.kind == WT_RESULT_END) {
                left--;
                continue;
            }
            if (one.kind == WT_RESULT_HANDLE) {
                far = one.handle;
            }
            got += wt_buf_size(one.buf);
            wt_buf_release(one.buf);
            OK(wt_stream_read(far, p.cq, 10, 5, NULL));
        }
        CHECK(got == len);
        OK(wt_stream_release(far));
        OK(wt_stream_release(near));
    }
    teardown(&p);
}

/* What the reader does not take waits at the sender. */
static void slow_reader(void) {
    enum { CHUNK = 65536, BUDGET = 4 * CHUNK, CHUNKS = 64 };
    static uint8_t chunk[CHUNK];
    pair p;
    wt_limits limits;
    wt_session_stats stats;
    wt_server_config server;
    wt_client_config client;
    wt_completion one;
    size_t written = 0;
    size_t read = 0;
    setup(&p);
    development(&server);
    insecure(&client);
    wt_limits_init(&limits);
    limits.max_queued_bytes_per_session = BUDGET;
    limits.max_queued_bytes_per_stream = BUDGET;
    server.limits = &limits;
    p.server = listen_on(&p, &server);
    p.client = session_with(&p, p.server, &client, &p.peer);
    wt_stream near = opened(&p);
    OK(wt_stream_write(near, p.cq, chunk, CHUNK, 3, NULL));
    done_with(p.cq, 3, WT_OK, WT_RESULT_NONE);
    wt_stream far = accepted(&p);

    /* A program that holds on to its buffers. */
    wt_buf *held[CHUNKS] = {0};
    size_t count = 0;
    OK(wt_stream_write(near, p.cq, chunk, CHUNK, 3, NULL));
    OK(wt_stream_read(far, p.cq, CHUNK, 5, NULL));
    while (wt_cq_wait(p.cq, &one, sizeof one, 1, 500) == 1) {
        OK(one.error.code);
        if (one.user_data == 3) {
            CHECK(++written < CHUNKS);
            OK(wt_stream_write(near, p.cq, chunk, CHUNK, 3, NULL));
        } else {
            CHECK(count < CHUNKS);
            read += wt_buf_size(one.buf);
            held[count++] = one.buf;
            OK(wt_stream_read(far, p.cq, CHUNK, 5, NULL));
        }
        OK(wt_session_get_stats(p.peer, &stats, sizeof stats));
        CHECK(stats.queued_bytes <= BUDGET);
    }
    CHECK(read > 0 && read <= BUDGET);
    /* Letting go of them moves it on. */
    for (size_t i = 0; i < count; i++) {
        wt_buf_release(held[i]);
    }
    one = done_with(p.cq, 5, WT_OK, WT_RESULT_BUFFER);
    wt_buf_release(one.buf);
    OK(wt_stream_release(near));
    OK(wt_stream_release(far));
    wt_buf_release(next(p.cq).buf);
    teardown(&p);
}

static void idle(void) {
    pair p;
    wt_limits limits;
    wt_server_config server;
    wt_client_config client;
    setup(&p);
    development(&server);
    insecure(&client);
    wt_limits_init(&limits);
    limits.idle_timeout_ms = 1000;
    limits.keep_alive_interval_ms = 0;
    server.limits = &limits;
    client.limits = &limits;
    p.server = listen_on(&p, &server);
    p.client = session_with(&p, p.server, &client, &p.peer);
    OK(wt_session_closed(p.client, p.cq, 1, NULL));
    OK(wt_session_closed(p.peer, p.cq, 1, NULL));
    for (int i = 0; i < 2; i++) {
        wt_completion one = next(p.cq);
        OK(one.error.code);
        CHECK(one.kind == WT_RESULT_CLOSED && one.error.session_code == 3990);
        size_t len;
        const uint8_t *reason = wt_buf_item(one.buf, 0, &len);
        CHECK(len == 22 && memcmp(reason, "E_SESSION_IDLE_TIMEOUT", len) == 0);
        wt_buf_release(one.buf);
    }
    teardown(&p);
}

/* Ends one operation that waits for what never comes. Takes the place of `op`:
 * its value, next to the submit that writes it, may be read before that. */
static void ended(pair *p, wt_status submitted, const wt_op *op) {
    OK(submitted);
    OK(wt_op_cancel(p->cq, *op));
    done(p->cq, *op, WT_E_CANCELLED, WT_RESULT_NONE);
}

/* Cancels one that may be over already, and releases what it gave. */
static void either(pair *p, wt_status submitted, const wt_op *op, wt_status (*release)(uint64_t)) {
    OK(submitted);
    OK(wt_op_cancel(p->cq, *op));
    wt_completion one = next(p->cq);
    CHECK(one.op == *op);
    CHECK(one.error.code == WT_OK || one.error.code == WT_E_CANCELLED);
    if (one.kind == WT_RESULT_HANDLE) {
        CHECK(release != NULL);
        OK(release(one.handle));
    }
}

static void every_operation_can_be_cancelled(void) {
    static const wt_bytes item = {(const uint8_t *)"x", 1};
    static uint8_t big[1 << 20];
    pair p;
    wt_op op;
    wt_server_config server;
    wt_client_config client;
    establish(&p);
    ended(&p, wt_server_accept(p.server, p.cq, 0, &op), &op);
    ended(&p, wt_session_closed(p.client, p.cq, 0, &op), &op);
    ended(&p, wt_session_draining(p.client, p.cq, 0, &op), &op);
    ended(&p, wt_session_read_datagrams(p.peer, p.cq, 1, 0, &op), &op);
    ended(&p, wt_session_accept_bidi(p.peer, p.cq, 0, &op), &op);
    ended(&p, wt_session_accept_uni(p.peer, p.cq, 0, &op), &op);
    ended(&p, wt_engine_read_log(p.engine, p.cq, 0, &op), &op);

    either(&p, wt_session_send_datagrams(p.client, p.cq, &item, 1, 0, &op), &op, NULL);
    either(&p, wt_session_open_bidi(p.client, p.cq, 1000, 0, &op), &op, wt_stream_release);
    either(&p, wt_session_open_uni(p.client, p.cq, 1000, 0, &op), &op, wt_stream_release);
    OK(wt_session_open_bidi(p.client, p.cq, LIMIT_MS, 1, NULL));
    wt_stream stream = done_with(p.cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    ended(&p, wt_stream_read(stream, p.cq, 1, 0, &op), &op);
    OK(wt_stream_write(stream, p.cq, TEXT("x"), 1, NULL));
    done_with(p.cq, 1, WT_OK, WT_RESULT_NONE);
    either(&p, wt_stream_finish(stream, p.cq, 0, &op), &op, NULL);
    OK(wt_stream_release(stream));
    OK(wt_session_open_uni(p.client, p.cq, LIMIT_MS, 1, NULL));
    stream = done_with(p.cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    either(&p, wt_stream_write(stream, p.cq, big, sizeof big, 0, &op), &op, NULL);
    OK(wt_stream_release(stream));

    development(&server);
    insecure(&client);
    either(&p, wt_server_listen(p.engine, p.cq, &server, 0, &op, NULL), &op, wt_server_release);
    OK(wt_server_accept(p.server, p.cq, 1, NULL));
    connect_to(&p, p.server, "/", &client, 2);
    wt_request request = done_with(p.cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_request_accept(request, p.cq, 3, &op));
    OK(wt_op_cancel(p.cq, op));
    /* The accept and the connect; the peer may see either ending. */
    for (int i = 0; i < 2; i++) {
        wt_completion one = next(p.cq);
        if (one.kind == WT_RESULT_HANDLE) {
            OK(wt_session_release(one.handle));
        }
    }
    OK(wt_request_release(request));
    either(&p, wt_server_close(p.server, p.cq, 0, &op), &op, NULL);
    teardown(&p);
}

static void many_engines(void) {
    for (int i = 0; i < 100; i++) {
        pair p;
        if (i % 10 == 0) {
            establish(&p);
        } else {
            setup(&p);
        }
        teardown(&p);
    }
}

void test_bounds(void) {
    short_streams();
    slow_reader();
    idle();
    every_operation_can_be_cancelled();
    many_engines();
}
