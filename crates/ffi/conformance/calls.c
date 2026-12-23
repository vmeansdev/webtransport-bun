/* Handles, queues and refused arguments: what needs no connection. */
#include "harness.h"

static void bad_handles(void) {
    pair p;
    wt_op op;
    wt_completion one;
    setup(&p);
    EXPECT(wt_session_close(0, 0, NULL, 0), WT_E_INVALID_HANDLE);
    EXPECT(wt_session_close(p.engine, 0, NULL, 0), WT_E_INVALID_HANDLE);
    EXPECT(wt_stream_read(p.cq, p.cq, 1, 0, &op), WT_E_INVALID_HANDLE);
    EXPECT(wt_cq_new(12345, 8, NULL, NULL, &p.cq), WT_E_INVALID_HANDLE);
    CHECK(wt_cq_wait(p.engine, &one, sizeof one, 1, 0) == -WT_E_INVALID_HANDLE);
    CHECK(wt_server_port(p.cq) == 0);
    CHECK(!wt_stream_can_read(p.cq));
    OK(wt_session_release(0));
    OK(wt_engine_release(p.engine));
    EXPECT(wt_engine_release(p.engine), WT_E_INVALID_HANDLE);
    OK(wt_cq_release(p.cq));
}

static void bad_pointers(void) {
    pair p;
    wt_cq cq;
    wt_completion one;
    setup(&p);
    EXPECT(wt_engine_new(NULL, NULL, NULL), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_cq_new(p.engine, 0, NULL, NULL, &cq), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_cq_new(p.engine, 1u << 21, NULL, NULL, &cq), WT_E_INVALID_ARGUMENT);
    EXPECT(wt_cq_new(p.engine, 8, NULL, NULL, NULL), WT_E_INVALID_ARGUMENT);
    CHECK(wt_cq_wait(p.cq, NULL, sizeof one, 1, 0) == -WT_E_INVALID_ARGUMENT);
    CHECK(wt_cq_wait(p.cq, &one, sizeof one - 4, 1, 0) == -WT_E_INVALID_ARGUMENT);
    CHECK(wt_cq_wait(p.cq, &one, sizeof one, 0, 0) == -WT_E_INVALID_ARGUMENT);
    CHECK(wt_cq_wait(p.cq, &one, sizeof one, 1, 0) == 0);
    CHECK(wt_buf_item(NULL, 0, NULL) == NULL && wt_buf_count(NULL) == 0);
    wt_buf_release(NULL);
    teardown(&p);
}

static void engine_configs(void) {
    pair p = {0};
    wt_error error;
    wt_engine_config config;
    wt_engine_config_init(&config);
    CHECK(config.struct_size == sizeof config && config.server_threads == 0);
    config.server_threads = 1025;
    EXPECT(wt_engine_new(&config, &p.engine, &error), WT_E_INVALID_ARGUMENT);
    CHECK(strstr(error.detail, "1 to 1024 server threads") != NULL && p.engine == 0);
    config.server_threads = 1;
    config.struct_size += 4;
    EXPECT(wt_engine_new(&config, &p.engine, &error), WT_E_INVALID_ARGUMENT);
    /* One thread is enough for a server. */
    config.struct_size = sizeof config;
    OK(wt_engine_new(&config, &p.engine, &error));
    OK(wt_cq_new(p.engine, 8, NULL, NULL, &p.cq));
    wt_server_config server;
    development(&server);
    OK(wt_server_release(listen_on(&p, &server)));
    teardown(&p);
}

static wt_status connecting(pair *p, const wt_client_config *config, wt_error *error) {
    wt_op op;
    return wt_client_connect(p->engine, p->cq, TEXT("https://127.0.0.1:1/"), config, 0, &op,
                             error);
}

static void client_configs(void) {
    static const uint8_t pin[32];
    pair p;
    wt_error error;
    wt_client_config config;
    wt_limits limits;
    setup(&p);
    wt_client_trust trust;
    wt_client_trust_init(&trust);
    insecure(&config);
    config.trust = &trust;
    trust.trust = WT_TRUST_INSECURE;
    trust.ca_pem = str("pem");
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    CHECK(error.code == WT_E_INVALID_ARGUMENT && error.detail[0] != 0);
    trust.trust = WT_TRUST_PINNED;
    trust.ca_pem = str("");
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    trust.trust = WT_TRUST_PLATFORM;
    trust.certificate_hashes = pin;
    trust.certificate_hash_count = 1;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    trust.trust = 99;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);

    insecure(&config);
    config.congestion_control = 3;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    insecure(&config);
    config.allow_pooling = 2;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    insecure(&config);
    config.server_name.data = (const uint8_t *)"\xff";
    config.server_name.len = 1;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    insecure(&config);
    config.struct_size += 8;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    config.struct_size = 0;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);

    insecure(&config);
    wt_limits_init(&limits);
    limits.idle_timeout_ms = 1;
    config.limits = &limits;
    EXPECT(connecting(&p, &config, &error), WT_E_INVALID_ARGUMENT);
    CHECK(strstr(error.detail, "idleTimeoutMs") != NULL);

    OK(wt_client_connect(p.engine, p.cq, TEXT("http://127.0.0.1/"), NULL, 9, NULL, NULL));
    done_with(p.cq, 9, WT_E_UNSUPPORTED_ARGUMENT, WT_RESULT_NONE);
    /* A call that worked says so in its error too. */
    CHECK(error.code != WT_OK);
    OK(wt_client_connect(p.engine, p.cq, TEXT("nowhere"), NULL, 9, NULL, &error));
    CHECK(error.code == WT_OK && error.detail[0] == 0);
    done_with(p.cq, 9, WT_E_INVALID_ARGUMENT, WT_RESULT_NONE);
    teardown(&p);
}

static void server_configs(void) {
    pair p;
    wt_op op;
    wt_error error;
    wt_server_config config;
    wt_rate_limits rates;
    setup(&p);
    wt_server_config_init(&config);
    config.host = str("127.0.0.1");
    EXPECT(wt_server_listen(p.engine, p.cq, &config, 0, &op, &error), WT_E_TLS);
    EXPECT(wt_server_listen(p.engine, p.cq, NULL, 0, &op, &error), WT_E_INVALID_ARGUMENT);
    development(&config);
    config.early_data = 7;
    EXPECT(wt_server_listen(p.engine, p.cq, &config, 0, &op, &error), WT_E_INVALID_ARGUMENT);
    development(&config);
    wt_rate_limits_init(&rates);
    rates.streams_per_sec = 0.0 / 1.0;
    rates.datagrams_burst = 1e308 * 10;
    config.rate_limits = &rates;
    EXPECT(wt_server_listen(p.engine, p.cq, &config, 0, &op, &error), WT_E_INVALID_ARGUMENT);
    development(&config);
    config.host = str("256.0.0.1");
    OK(wt_server_listen(p.engine, p.cq, &config, 0, &op, &error));
    CHECK(next(p.cq).error.code != WT_OK);
    teardown(&p);
}

static void queue_limits(void) {
    pair p;
    wt_cq small;
    wt_op first;
    wt_completion one;
    establish(&p);
    OK(wt_cq_new(p.engine, 1, NULL, NULL, &small));
    OK(wt_session_closed(p.client, small, 1, &first));
    EXPECT(wt_session_closed(p.client, small, 2, NULL), WT_E_QUEUE_FULL);
    OK(wt_op_cancel(small, first));
    EXPECT(wt_session_closed(p.client, small, 2, NULL), WT_E_QUEUE_FULL);
    done_with(small, 1, WT_E_CANCELLED, WT_RESULT_NONE);
    OK(wt_op_cancel(small, first));
    CHECK(wt_cq_wait(small, &one, sizeof one, 1, 0) == 0);
    OK(wt_session_closed(p.client, small, 3, NULL));
    OK(wt_cq_close(small));
    EXPECT(wt_session_closed(p.client, small, 4, NULL), WT_E_QUEUE_CLOSED);
    done_with(small, 3, WT_E_CANCELLED, WT_RESULT_NONE);
    CHECK(wt_cq_wait(small, &one, sizeof one, 1, -1) == -WT_E_QUEUE_CLOSED);
    OK(wt_cq_release(small));
    teardown(&p);
}

static void count_wake(void *context) {
    ++*(int *)context;
}

static void wake_function(void) {
    pair p;
    wt_cq cq;
    int calls = 0;
    static const uint8_t byte[1] = {1};
    const wt_bytes item = {byte, 1};
    establish(&p);
    OK(wt_cq_new(p.engine, 8, count_wake, &calls, &cq));
    /* Completes inside the submit, so the calls are on this thread. */
    OK(wt_session_send_datagrams(p.client, cq, &item, 1, 1, NULL));
    OK(wt_session_send_datagrams(p.client, cq, &item, 1, 2, NULL));
    CHECK(calls == 1);
    done_with(cq, 1, WT_OK, WT_RESULT_NONE);
    done_with(cq, 2, WT_OK, WT_RESULT_NONE);
    OK(wt_session_send_datagrams(p.client, cq, &item, 1, 3, NULL));
    CHECK(calls == 2);
    OK(wt_cq_release(cq));
    teardown(&p);
}

void test_calls(void) {
    CHECK(wt_abi_version() == WT_ABI_VERSION);
    bad_handles();
    bad_pointers();
    engine_configs();
    client_configs();
    server_configs();
    queue_limits();
    wake_function();
}
