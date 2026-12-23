/* A server that decides about each request. */
#include "harness.h"

static wt_request request_for(pair *p, const char *path, uint64_t user) {
    wt_client_config config;
    insecure(&config);
    OK(wt_server_accept(p->server, p->cq, 1, NULL));
    connect_to(p, p->server, path, &config, user);
    return done_with(p->cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
}

static void start(pair *p) {
    wt_server_config config;
    setup(p);
    development(&config);
    p->server = listen_on(p, &config);
}

static void details(void) {
    pair p;
    wt_request_details info;
    wt_str name;
    wt_str value;
    start(&p);
    wt_request request = request_for(&p, "/room?x=1", 2);
    OK(wt_request_info(request, &info, sizeof info));
    CHECK(info.path.len == 9 && memcmp(info.path.data, "/room?x=1", 9) == 0);
    CHECK(info.authority.len > 10 && memcmp(info.authority.data, "127.0.0.1:", 10) == 0);
    CHECK(info.origin.data == NULL && info.origin.len == 0);
    CHECK(strcmp(info.peer_ip, "127.0.0.1") == 0 && info.peer_port != 0);
    CHECK(info.early_data == 0);
    for (size_t i = 0; i < info.header_count; i++) {
        OK(wt_request_header(request, i, &name, &value));
        CHECK(name.len > 0 && name.data[0] != ':');
    }
    EXPECT(wt_request_header(request, info.header_count, &name, &value), WT_E_INVALID_ARGUMENT);
    OK(wt_request_release(request));
    CHECK(next(p.cq).error.code != WT_OK);
    teardown(&p);
}

static void rejections(void) {
    static const uint32_t statuses[] = {
        WT_REJECT_FORBIDDEN,
        WT_REJECT_NOT_FOUND,
        WT_REJECT_TOO_MANY_REQUESTS,
    };
    pair p;
    start(&p);
    for (size_t i = 0; i < 3; i++) {
        wt_request request = request_for(&p, "/", 2);
        EXPECT(wt_request_reject(request, 500), WT_E_INVALID_ARGUMENT);
        OK(wt_request_reject(request, statuses[i]));
        EXPECT(wt_request_reject(request, statuses[i]), WT_E_INVALID_ARGUMENT);
        EXPECT(wt_request_accept(request, p.cq, 3, NULL), WT_E_INVALID_ARGUMENT);
        wt_completion refused = next(p.cq);
        CHECK(refused.user_data == 2 && refused.error.code != WT_OK && refused.handle == 0);
        OK(wt_request_release(request));
    }
    teardown(&p);
}

/* An accepted session that nobody collects closes instead of leaking. */
static void uncollected_session(void) {
    pair p;
    wt_cq other;
    start(&p);
    OK(wt_cq_new(p.engine, 4, NULL, NULL, &other));
    wt_request request = request_for(&p, "/", 2);
    OK(wt_request_accept(request, other, 3, NULL));
    OK(wt_request_release(request));
    p.client = done_with(p.cq, 2, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_session_closed(p.client, p.cq, 4, NULL));
    OK(wt_cq_release(other));
    wt_buf_release(done_with(p.cq, 4, WT_OK, WT_RESULT_CLOSED).buf);
    teardown(&p);
}

static void undecided_until_the_deadline(void) {
    pair p;
    wt_server_config config;
    wt_limits limits;
    setup(&p);
    development(&config);
    wt_limits_init(&limits);
    limits.handshake_timeout_ms = 300;
    config.limits = &limits;
    p.server = listen_on(&p, &config);
    wt_request request = request_for(&p, "/", 2);
    CHECK(next(p.cq).error.code != WT_OK);
    OK(wt_request_accept(request, p.cq, 3, NULL));
    CHECK(done_with(p.cq, 3, WT_E_SESSION_CLOSED, WT_RESULT_NONE).handle == 0);
    OK(wt_request_release(request));
    teardown(&p);
}

void test_requests(void) {
    details();
    rejections();
    uncollected_session();
    undecided_until_the_deadline();
}
