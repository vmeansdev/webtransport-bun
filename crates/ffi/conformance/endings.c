/* What is pending when its queue, server or engine goes. */
#include "harness.h"

/* Submits one of everything that would wait forever, 9 in all. */
static void wait_for_everything(pair *p) {
    OK(wt_session_closed(p->client, p->cq, 100, NULL));
    OK(wt_session_closed(p->peer, p->cq, 101, NULL));
    OK(wt_session_draining(p->client, p->cq, 102, NULL));
    OK(wt_session_read_datagrams(p->client, p->cq, 1, 103, NULL));
    OK(wt_session_read_datagrams(p->peer, p->cq, 1, 104, NULL));
    OK(wt_session_accept_bidi(p->client, p->cq, 105, NULL));
    OK(wt_session_accept_uni(p->peer, p->cq, 106, NULL));
    OK(wt_server_accept(p->server, p->cq, 107, NULL));
    OK(wt_engine_read_log(p->engine, p->cq, 108, NULL));
}

/* Collects the nine, each once, and says how each ended. */
static void collect(pair *p, wt_completion ended[9]) {
    int seen[9] = {0};
    for (int i = 0; i < 9; i++) {
        wt_completion one = next(p->cq);
        CHECK(one.user_data >= 100 && one.user_data < 109);
        CHECK(!seen[one.user_data - 100]++);
        ended[one.user_data - 100] = one;
        wt_buf_release(one.buf);
    }
}

static void nothing_more(wt_cq cq) {
    wt_completion one;
    CHECK(wt_cq_wait(cq, &one, sizeof one, 1, -1) == -WT_E_QUEUE_CLOSED);
}

static void queue_closes(void) {
    pair p;
    wt_completion ended[9];
    establish(&p);
    wait_for_everything(&p);
    OK(wt_cq_close(p.cq));
    collect(&p, ended);
    for (int i = 0; i < 9; i++) {
        EXPECT(ended[i].error.code, WT_E_CANCELLED);
    }
    nothing_more(p.cq);
    OK(wt_cq_release(p.cq));
    OK(wt_cq_new(p.engine, 4, NULL, NULL, &p.cq));
    teardown(&p);
}

static void server_closes(void) {
    pair p;
    wt_op closing;
    wt_op again;
    wt_completion one;
    establish(&p);
    OK(wt_session_closed(p.client, p.cq, 1, NULL));
    one.kind = 0;
    OK(wt_server_close(p.server, p.cq, 2, &closing));
    OK(wt_server_close(p.server, p.cq, 3, &again));
    CHECK(closing != again);
    for (int i = 0; i < 3; i++) {
        one = next(p.cq);
        OK(one.error.code);
        if (one.user_data == 1) {
            CHECK(one.error.session_code == 3993);
            CHECK(same(one.buf, 0, "E_SERVER_CLOSING"));
            wt_buf_release(one.buf);
        }
    }
    OK(wt_server_accept(p.server, p.cq, 4, NULL));
    done_with(p.cq, 4, WT_OK, WT_RESULT_END);
    teardown(&p);
}

static void engine_shuts_down(void) {
    pair p;
    wt_op op;
    wt_completion ended[9];
    establish(&p);
    wait_for_everything(&p);
    OK(wt_engine_shutdown(p.engine, p.cq, LIMIT_MS, 0, &op));
    collect(&p, ended);
    done(p.cq, op, WT_OK, WT_RESULT_NONE);
    CHECK(ended[0].kind == WT_RESULT_CLOSED && ended[1].kind == WT_RESULT_CLOSED);
    CHECK(ended[7].kind == WT_RESULT_END);
    EXPECT(ended[8].error.code, WT_E_SESSION_CLOSED);
    nothing_more(p.cq);
    EXPECT(wt_session_closed(p.client, p.cq, 1, NULL), WT_E_SESSION_CLOSED);
    wt_cq late;
    EXPECT(wt_cq_new(p.engine, 4, NULL, NULL, &late), WT_E_SESSION_CLOSED);
    OK(wt_session_release(p.client));
    OK(wt_session_release(p.peer));
    OK(wt_server_release(p.server));
    OK(wt_cq_release(p.cq));
    OK(wt_engine_release(p.engine));
}

/* Releasing the engine with everything still going stops it where it is. */
static void engine_is_released(void) {
    pair p;
    wt_completion ended[9];
    establish(&p);
    wait_for_everything(&p);
    OK(wt_engine_release(p.engine));
    collect(&p, ended);
    nothing_more(p.cq);
    OK(wt_session_release(p.client));
    OK(wt_session_release(p.peer));
    OK(wt_server_release(p.server));
    OK(wt_cq_release(p.cq));
}

static void connects_can_be_cancelled(void) {
    pair p;
    wt_op op;
    wt_client_config client;
    setup(&p);
    insecure(&client);
    /* Nothing answers on the discard port. */
    OK(wt_client_connect(p.engine, p.cq, TEXT("https://127.0.0.1:9/"), &client, 1, &op, NULL));
    OK(wt_op_cancel(p.cq, op));
    done(p.cq, op, WT_E_CANCELLED, WT_RESULT_NONE);
    teardown(&p);
}

static void logs(void) {
    pair p;
    wt_op op;
    wt_client_config client;
    wt_limits limits;
    setup(&p);
    insecure(&client);
    wt_limits_init(&limits);
    limits.handshake_timeout_ms = 200;
    client.limits = &limits;
    client.log = 1;
    client.debug = 1;
    OK(wt_engine_read_log(p.engine, p.cq, 1, NULL));
    OK(wt_client_connect(p.engine, p.cq, TEXT("https://127.0.0.1:9/"), &client, 2, &op, NULL));
    for (int i = 0; i < 2; i++) {
        wt_completion one = next(p.cq);
        if (one.user_data == 2) {
            CHECK(one.error.code != WT_OK);
            continue;
        }
        size_t len;
        const char *message = (const char *)wt_buf_item(one.buf, 0, &len);
        CHECK(wt_buf_count(one.buf) == 3 && one.count == WT_LOG_WARN);
        CHECK(len > 14 && strncmp(message, "connect failed", 14) == 0);
        wt_buf_release(one.buf);
    }
    teardown(&p);
}

void test_endings(void) {
    queue_closes();
    server_closes();
    engine_shuts_down();
    engine_is_released();
    connects_can_be_cancelled();
    logs();
}
