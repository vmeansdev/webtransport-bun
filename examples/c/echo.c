/*
 * A server that sends datagrams back, and a client that asks it to, in one
 * process and on one queue. A real server and client differ in where they run
 * and in their certificates.
 *
 * Safe C (https://safe-c-project.github.io) accepts this file, and any C
 * compiler builds it: cc -Icrates/ffi/include examples/c/echo.c -lwebtransport
 */
#include "webtransport.h"

#include <stdio.h>

/* What an operation was for, which its completion brings back. */
enum { LISTEN = 1, ACCEPT, CONNECT, ADMIT, REQUEST, REPLY, ASK, ANSWER, STOP };

typedef struct {
    wt_engine engine;
    wt_cq queue;
    wt_server server;
    wt_session server_side;
    wt_session client_side;
    bool stopped;
} app;

static bool ok(wt_status status, const char *what) {
    if (status != WT_OK) {
        fprintf(stderr, "%s failed: %d\n", what, status);
    }
    return status == WT_OK;
}

static bool listen_on(const app *a) {
    wt_server_config config;
    wt_server_config_init(&config);
    config.host.data = (const uint8_t *)"127.0.0.1";
    config.host.len = 9;
    config.self_signed = 1;
    return ok(wt_server_listen(a->engine, a->queue, &config, LISTEN, NULL, NULL), "listen");
}

static bool connect_to(const app *a) {
    wt_client_config config;
    wt_client_trust trust;
    wt_client_config_init(&config);
    wt_client_trust_init(&trust);
    /* The server made its certificate up. Never trust like this over a
     * network. */
    trust.trust = WT_TRUST_INSECURE;
    config.trust = &trust;
    uint8_t url[] = "https://127.0.0.1:00000/echo";
    uint32_t port = wt_server_port(a->server);
    for (size_t digit = 22; digit > 17; digit--) {
        url[digit] = (uint8_t)('0' + port % 10);
        port /= 10;
    }
    return ok(wt_client_connect(a->engine, a->queue, url, sizeof url - 1, &config, CONNECT, NULL,
                                NULL),
              "connect");
}

/* Sends what came in back, and waits for more. */
static bool reply(const app *a, const wt_buf *WT_NULLABLE received) {
    wt_bytes items[8] = {0};
    size_t count = 0;
    for (; count < wt_buf_count(received) && count < 8; count++) {
        size_t len = 0;
        items[count].data = wt_buf_item(received, count, &len);
        items[count].len = len;
    }
    return ok(wt_session_send_datagrams(a->server_side, a->queue, items, count, REPLY, NULL),
              "reply") &&
           ok(wt_session_read_datagrams(a->server_side, a->queue, 8, REQUEST, NULL), "read");
}

static bool ask(const app *a) {
    wt_bytes question = {(const uint8_t *)"hello", 5};
    return ok(wt_session_send_datagrams(a->client_side, a->queue, &question, 1, ASK, NULL),
              "ask") &&
           ok(wt_session_read_datagrams(a->client_side, a->queue, 1, ANSWER, NULL), "read");
}

static bool answered(app *a, const wt_buf *WT_NULLABLE answer) {
    uint8_t word[16] = {0};
    if (!ok(wt_buf_copy(answer, word, sizeof word - 1), "copy")) {
        return false;
    }
    for (size_t i = 0; i < wt_buf_size(answer) && i < sizeof word; i++) {
        putchar(word[i]);
    }
    putchar('\n');
    return ok(wt_engine_shutdown(a->engine, a->queue, 5000, STOP, NULL), "shutdown");
}

/* Goes on from an operation that is over. */
static bool step(app *a, uint64_t what, uint64_t handle, const wt_buf *WT_NULLABLE buf) {
    switch (what) {
    case LISTEN:
        a->server = handle;
        return ok(wt_server_accept(a->server, a->queue, ACCEPT, NULL), "accept") && connect_to(a);
    case ACCEPT: {
        /* Here a server looks at the path, the origin and the headers. */
        bool admitted = ok(wt_request_accept(handle, a->queue, ADMIT, NULL), "admit");
        return ok(wt_request_release(handle), "release") && admitted;
    }
    case ADMIT:
        a->server_side = handle;
        return ok(wt_session_read_datagrams(a->server_side, a->queue, 8, REQUEST, NULL), "read");
    case CONNECT:
        a->client_side = handle;
        return ask(a);
    case REQUEST:
        return reply(a, buf);
    case ANSWER:
        return answered(a, buf);
    case STOP:
        a->stopped = true;
        return true;
    default:
        return true;
    }
}

static bool run(app *a) {
    if (!listen_on(a)) {
        return false;
    }
    while (!a->stopped) {
        wt_completion done = {0};
        bool arrived = wt_cq_wait(a->queue, &done, sizeof done, 1, 30000) == 1;
        if (!arrived) {
            fprintf(stderr, "nothing happened for 30 seconds\n");
        }
        /* The shutdown ends whatever still waits. */
        bool ended = done.error.code == WT_E_SESSION_CLOSED || done.kind == WT_RESULT_END;
        bool good = arrived && (ended || (ok(done.error.code, "operation") &&
                                          step(a, done.user_data, done.handle, done.buf)));
        wt_buf_release(WT_TAKE(done.buf));
        if (!good) {
            return false;
        }
    }
    return true;
}

int main(void) {
    app a = {0};
    if (!ok(wt_engine_new(NULL, &a.engine, NULL), "engine") ||
        !ok(wt_cq_new(a.engine, 64, NULL, NULL, &a.queue), "queue")) {
        return 1;
    }
    bool good = run(&a);
    wt_session_release(a.client_side);
    wt_session_release(a.server_side);
    wt_server_release(a.server);
    wt_engine_release(a.engine);
    wt_cq_release(a.queue);
    return good ? 0 : 1;
}
