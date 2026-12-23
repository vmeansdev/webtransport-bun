#include "harness.h"

wt_completion next_at(place at, wt_cq cq) {
    wt_completion one;
    int32_t count = wt_cq_wait(cq, &one, sizeof one, 1, LIMIT_MS);
    if (count != 1) {
        fprintf(stderr, "%s:%d: waited for a completion, got %d\n", at.file, at.line, count);
        exit(1);
    }
    return one;
}

static void is(place at, const wt_completion *one, wt_status status, uint32_t kind) {
    if (one->error.code != status || one->kind != kind) {
        fprintf(stderr, "%s:%d: operation %llu gave status %d kind %u (%s), not %d kind %u\n",
                at.file, at.line, (unsigned long long)one->user_data, one->error.code, one->kind,
                one->error.detail, status, kind);
        exit(1);
    }
}

wt_completion done_at(place at, wt_cq cq, wt_op op, wt_status status, uint32_t kind) {
    wt_completion one = next_at(at, cq);
    if (one.op != op) {
        fprintf(stderr, "%s:%d: another operation completed\n", at.file, at.line);
        exit(1);
    }
    is(at, &one, status, kind);
    return one;
}

wt_completion done_with_at(place at, wt_cq cq, uint64_t user, wt_status status, uint32_t kind) {
    wt_completion one = next_at(at, cq);
    if (one.user_data != user) {
        fprintf(stderr, "%s:%d: operation %llu completed (%s), not %llu\n", at.file, at.line,
                (unsigned long long)one.user_data, one.error.detail, (unsigned long long)user);
        exit(1);
    }
    is(at, &one, status, kind);
    return one;
}

void setup(pair *p) {
    memset(p, 0, sizeof *p);
    OK(wt_engine_new(&p->engine, NULL));
    OK(wt_cq_new(p->engine, 256, NULL, NULL, &p->cq));
}

void development(wt_server_config *config) {
    wt_server_config_init(config);
    config->host = str("127.0.0.1");
    config->self_signed = 1;
}

wt_server listen_on(pair *p, const wt_server_config *config) {
    wt_op op;
    wt_error error;
    wt_status status = wt_server_listen(p->engine, p->cq, config, 0, &op, &error);
    if (status != WT_OK) {
        fprintf(stderr, "listen: %s\n", error.detail);
        exit(1);
    }
    return done(p->cq, op, WT_OK, WT_RESULT_HANDLE).handle;
}

void insecure(wt_client_config *config) {
    wt_client_config_init(config);
    static wt_client_trust any;
    wt_client_trust_init(&any);
    any.trust = WT_TRUST_INSECURE;
    config->trust = &any;
}

wt_op connect_to(pair *p, wt_server server, const char *path,
                 const wt_client_config *config, uint64_t user) {
    char url[256];
    wt_op op;
    wt_error error;
    int len = snprintf(url, sizeof url, "https://127.0.0.1:%u%s", wt_server_port(server), path);
    wt_status status = wt_client_connect(p->engine, p->cq, (const uint8_t *)url, (size_t)len,
                                         config, user, &op, &error);
    if (status != WT_OK) {
        fprintf(stderr, "connect: %s\n", error.detail);
        exit(1);
    }
    return op;
}

wt_session session_with(pair *p, wt_server server, const wt_client_config *config,
                        wt_session *peer) {
    wt_session client = 0;
    int left = 2;
    OK(wt_server_accept(server, p->cq, 1, NULL));
    wt_request request = 0;
    connect_to(p, server, "/", config, 2);
    request = done_with(p->cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_request_accept(request, p->cq, 3, NULL));
    while (left--) {
        wt_completion one = next(p->cq);
        if (one.error.code != WT_OK) {
            fprintf(stderr, "session: %s\n", one.error.detail);
            exit(1);
        }
        if (one.user_data == 2) {
            client = one.handle;
        } else {
            CHECK(one.user_data == 3);
            *peer = one.handle;
        }
    }
    OK(wt_request_release(request));
    return client;
}

void establish(pair *p) {
    wt_server_config server;
    wt_client_config client;
    setup(p);
    development(&server);
    insecure(&client);
    p->server = listen_on(p, &server);
    p->client = session_with(p, p->server, &client, &p->peer);
}

void teardown(pair *p) {
    wt_op op;
    OK(wt_session_release(p->client));
    OK(wt_session_release(p->peer));
    OK(wt_server_release(p->server));
    OK(wt_engine_shutdown(p->engine, p->cq, LIMIT_MS, 0, &op));
    done(p->cq, op, WT_OK, WT_RESULT_NONE);
    OK(wt_cq_release(p->cq));
    OK(wt_engine_release(p->engine));
}

int same(const wt_buf *buf, size_t index, const char *text) {
    size_t len;
    const uint8_t *data = wt_buf_item(buf, index, &len);
    return data != NULL && len == strlen(text) && memcmp(data, text, len) == 0;
}

int main(int argc, char **argv) {
    static const struct {
        const char *name;
        void (*run)(void);
    } groups[] = {
        {"calls", test_calls},       {"sessions", test_sessions},
        {"datagrams", test_datagrams}, {"streams", test_streams},
        {"requests", test_requests}, {"certificates", test_certificates},
        {"endings", test_endings},   {"threads", test_threads},
        {"deployment", test_deployment},
        {"experimental", test_experimental},
    };
    for (size_t i = 0; i < sizeof groups / sizeof *groups; i++) {
        if (argc > 1 && strcmp(argv[1], groups[i].name) != 0) {
            continue;
        }
        groups[i].run();
        printf("ok %s\n", groups[i].name);
        fflush(stdout);
    }
    return 0;
}
