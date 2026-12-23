/*
 * A libFuzzer target: calls the library in any order, with configs, text and
 * handles made of the input. It calls correctly, by the rules of the header:
 * what may vary is values, order and which object a handle is of.
 *
 * scripts/fuzz-c-api.ts builds and runs it.
 */
#include "../conformance/harness.h"
#include "webtransport_experimental.h"

enum { HANDLES = 24, SMALL = 64 };

typedef struct {
    const uint8_t *at;
    size_t left;
} input;

typedef struct {
    pair p;
    wt_cq spare;
    /* Accepted and not completed, by queue: the main one and the spare. */
    size_t pending[2];
    uint64_t handles[HANDLES];
    size_t next_handle;
    wt_op ops[8];
    size_t next_op;
} world;

static uint8_t byte(input *in) {
    if (in->left == 0) {
        return 0;
    }
    in->left--;
    return *in->at++;
}

static uint64_t number(input *in) {
    uint64_t value = 0;
    /* Small ones, edges and anything. */
    uint8_t kind = byte(in);
    if (kind < 160) {
        return kind % 40;
    }
    if (kind < 200) {
        return UINT64_MAX - kind % 4;
    }
    for (int i = 0; i < 8; i++) {
        value = value << 8 | byte(in);
    }
    return kind < 230 ? value >> 40 : value;
}

static double real(input *in) {
    uint64_t bits = number(in);
    double value;
    memcpy(&value, &bits, sizeof value);
    return bits < 1000 ? (double)bits : value;
}

/* Text of the input itself, so that reading past it is caught. */
static wt_str text(input *in, size_t most) {
    wt_str some = {NULL, 0};
    size_t len = byte(in) % (most + 1);
    some.len = len < in->left ? len : in->left;
    some.data = some.len > 0 || byte(in) % 2 ? in->at : NULL;
    in->at += some.len;
    in->left -= some.len;
    return some;
}

static void keep(world *w, uint64_t handle) {
    w->handles[w->next_handle++ % HANDLES] = handle;
}

static uint64_t handle(world *w, input *in) {
    uint8_t which = byte(in);
    uint64_t one = w->handles[which % HANDLES];
    /* Now and then the generation or the slot of another. */
    return which < 240 ? one : one ^ (UINT64_C(1) << (byte(in) % 64));
}

static wt_status known(wt_status status) {
    CHECK((status >= WT_OK && status <= WT_E_INTERNAL) ||
          (status >= WT_E_WOULD_BLOCK && status <= WT_E_EXPERIMENTAL));
    return status;
}

/* What every submit is followed by. Takes the place of `op`: its value, next to
 * the submit that writes it, may be read before that. */
static void submitted(world *w, int queue, wt_status status, const wt_op *op) {
    if (known(status) == WT_OK) {
        w->pending[queue]++;
        w->ops[w->next_op++ % 8] = *op;
    }
}

static void gave(wt_buf *buf) {
    uint8_t copy[SMALL];
    size_t total = 0;
    for (size_t i = 0; i < wt_buf_count(buf); i++) {
        size_t len = 0;
        const uint8_t *item = wt_buf_item(buf, i, &len);
        CHECK(item != NULL || len == 0);
        total += len;
    }
    CHECK(total == wt_buf_size(buf));
    CHECK(buf == NULL || wt_buf_copy(buf, copy, sizeof copy) ==
                             (total <= sizeof copy ? WT_OK : WT_E_INVALID_ARGUMENT));
    wt_buf_release(buf);
}

/* Takes what completed. False once the queue is closed and empty. */
static bool collect(world *w, int queue, int32_t timeout_ms) {
    wt_completion some[4];
    int32_t count = wt_cq_wait(queue ? w->spare : w->p.cq, some, sizeof some[0], 4, timeout_ms);
    if (count < 0) {
        CHECK(-count == WT_E_QUEUE_CLOSED && w->pending[queue] == 0);
        return false;
    }
    CHECK((size_t)count <= w->pending[queue]);
    w->pending[queue] -= (size_t)count;
    for (int32_t i = 0; i < count; i++) {
        known(some[i].error.code);
        CHECK(some[i].error.code == WT_OK || (some[i].handle == 0 && some[i].buf == NULL));
        CHECK(memchr(some[i].error.detail, 0, sizeof some[i].error.detail) != NULL);
        if (some[i].handle != 0) {
            keep(w, some[i].handle);
        }
        gave(some[i].buf);
    }
    return true;
}

static void limits_of(input *in, wt_limits *limits) {
    wt_limits_init(limits);
    uint64_t *const fields[] = {
        &limits->max_sessions,
        &limits->max_handshakes_in_flight,
        &limits->max_streams_per_session_bidi,
        &limits->max_streams_global,
        &limits->max_datagram_size,
        &limits->max_queued_bytes_global,
        &limits->max_queued_bytes_per_session,
        &limits->max_queued_bytes_per_stream,
        &limits->stream_receive_window,
        &limits->send_window,
        &limits->backpressure_timeout_ms,
        &limits->handshake_timeout_ms,
        &limits->idle_timeout_ms,
        &limits->keep_alive_interval_ms,
    };
    for (uint8_t left = byte(in) % 4; left > 0; left--) {
        *fields[byte(in) % (sizeof fields / sizeof *fields)] = number(in);
    }
}

static void trust_of(input *in, wt_client_trust *trust) {
    wt_client_trust_init(trust);
    trust->trust = byte(in) % 5;
    if (trust->trust == WT_TRUST_CA || byte(in) > 250) {
        trust->ca_pem = text(in, 200);
    }
    if (trust->trust == WT_TRUST_PINNED || byte(in) > 250) {
        wt_str hashes = text(in, 96);
        trust->certificate_hashes = hashes.data;
        trust->certificate_hash_count = hashes.len / 32;
    }
}

static void connecting(world *w, input *in) {
    wt_op op = 0;
    wt_error error;
    wt_limits limits;
    wt_client_trust trust;
    wt_client_config config;
    wt_client_config_init(&config);
    limits_of(in, &limits);
    trust_of(in, &trust);
    config.congestion_control = byte(in) % 4;
    config.trust = &trust;
    config.limits = &limits;
    config.server_name = text(in, 20);
    config.qpack_max_table_capacity = number(in);
    config.allow_pooling = byte(in) % 8 == 1;
    config.enable_0rtt = byte(in) % 4 == 1;
    config.require_unreliable = byte(in) % 2;
    /* The host is this machine whatever follows, or there is no URL. */
    char url[128];
    wt_str path = text(in, 60);
    int start = 0;
    if (byte(in) % 8 != 0) {
        start = snprintf(url, sizeof url, "https://127.0.0.1:%u/", wt_server_port(w->p.server));
    }
    if (path.len > 0) {
        memcpy(url + start, path.data, path.len);
    }
    if (start == 0 && path.len > 4 && memcmp(url, "http", 4) == 0) {
        return;
    }
    wt_status status = wt_client_connect(w->p.engine, w->p.cq, (const uint8_t *)url,
                                         (size_t)start + path.len, &config, 0, &op, &error);
    CHECK(error.code == status);
    submitted(w, 0, status, &op);
}

static void listening(world *w, input *in) {
    wt_op op = 0;
    wt_error error;
    wt_limits limits;
    wt_rate_limits rates;
    wt_quic_lb_config lb = {sizeof lb, 0, 0, 0, NULL, 0};
    wt_sni_cert sni;
    wt_server_config config;
    wt_experimental_pacer pacer;
    development(&config);
    limits_of(in, &limits);
    wt_rate_limits_init(&rates);
    config.limits = &limits;
    uint8_t what = byte(in);
    if (what & 1) {
        rates.handshakes_per_sec = real(in);
        rates.streams_burst = real(in);
        rates.datagrams_per_sec = real(in);
        config.rate_limits = &rates;
    }
    if (what & 2) {
        wt_str id = text(in, 20);
        lb.nonce_len = (uint32_t)number(in);
        lb.config_rotation = (uint32_t)number(in);
        lb.server_id = id.data;
        lb.server_id_len = id.len;
        config.quic_lb = &lb;
    }
    if (what & 4) {
        sni.server_name = text(in, 20);
        sni.cert_pem = text(in, 100);
        sni.key_pem = text(in, 100);
        config.sni_certs = &sni;
        config.sni_cert_count = 1;
    }
    if (what & 8) {
        config.cert_pem = text(in, 200);
        config.key_pem = text(in, 200);
        config.self_signed = byte(in) % 3;
    }
    if (what & 16) {
        config.unknown_sni = byte(in) % 4;
        config.early_data = byte(in) % 4;
        config.congestion_control = byte(in) % 4;
        config.qpack_max_table_capacity = number(in);
        config.reuse_port = byte(in) % 3;
    }
    wt_status status;
    if (what & 32) {
        wt_experimental_pacer_init(&pacer);
        pacer.rate = number(in);
        pacer.clump = number(in);
        pacer.queue_ms = number(in);
        status = wt_experimental_server_listen_paced(w->p.engine, w->p.cq, &config, &pacer, 0, &op,
                                                     &error);
    } else {
        status = wt_server_listen(w->p.engine, w->p.cq, &config, 0, &op, &error);
    }
    CHECK(error.code == status);
    submitted(w, 0, status, &op);
}

static void updating(world *w, input *in) {
    wt_error error;
    wt_tls_update update;
    wt_sni_cert sni = {text(in, 20), text(in, 100), text(in, 100)};
    wt_str name = text(in, 20);
    wt_tls_update_init(&update);
    update.unknown_sni = byte(in) % 4;
    update.cert_pem = text(in, 100);
    update.key_pem = text(in, 100);
    update.sni_certs = &sni;
    update.sni_cert_count = byte(in) % 2;
    update.remove_names = &name;
    update.remove_name_count = byte(in) % 2;
    update.replace_sni = byte(in) % 3;
    CHECK(known(wt_server_update_tls(handle(w, in), &update, &error)) == error.code);
}

static void tickets(world *w, input *in) {
    wt_error error;
    uint8_t imported;
    wt_client_trust trust;
    trust_of(in, &trust);
    wt_str token = text(in, 250);
    known(wt_engine_import_tickets(w->p.engine, &trust, token.data, token.len, &imported, &error));
    gave(wt_engine_export_tickets(w->p.engine, &trust, token.data, token.len, &error));
    known(error.code);
}

static void reflecting(world *w, input *in) {
    wt_error error;
    wt_experimental_reflect_match matches[2];
    wt_experimental_reflect_edit edits[2];
    wt_experimental_reflect_rule rule = {.struct_size = sizeof rule};
    for (int i = 0; i < 2; i++) {
        wt_str data = text(in, 8);
        matches[i] = (wt_experimental_reflect_match){(uint32_t)number(in), 0, data.data, data.len};
        edits[i] = (wt_experimental_reflect_edit){byte(in) % 5, (uint32_t)number(in),
                                                  (uint32_t)number(in), (uint32_t)number(in),
                                                  (uint32_t)number(in)};
    }
    rule.min_length = (uint32_t)number(in);
    rule.reply_length = (uint32_t)number(in);
    rule.matches = matches;
    rule.match_count = byte(in) % 3;
    rule.edits = edits;
    rule.edit_count = byte(in) % 3;
    known(wt_experimental_server_set_reflector(handle(w, in), byte(in) % 4 ? &rule : NULL, &error));
}

static void sinking(world *w, input *in) {
    wt_error error;
    wt_experimental_sink sink = 0;
    wt_experimental_sink_options options;
    wt_experimental_sink_options_init(&options);
    if (byte(in) % 2) {
        options.capacity = byte(in) % 4 ? 1u << 16 : (uint32_t)number(in) & 0xfffff;
        options.drop_newest = byte(in) % 3;
        options.framing = byte(in) % 3;
        options.length_width = byte(in) % 10;
        options.header_size = byte(in) % 40;
        options.length_offset = byte(in) % 40;
        options.length_big_endian = byte(in) % 2;
        options.length_includes_header = byte(in) % 2;
        options.max_message_size = (uint32_t)number(in);
        options.idle_timeout_ms = number(in);
    }
    if (known(wt_experimental_stream_open_sink(handle(w, in), &options, &sink, &error)) == WT_OK) {
        keep(w, sink);
    }
}

static void sink_reading(world *w, input *in) {
    wt_experimental_sink_record record;
    wt_experimental_sink_stats stats;
    wt_experimental_sink sink = handle(w, in);
    if (known(wt_experimental_sink_peek(sink, &record)) == WT_OK) {
        uint8_t sum = 0;
        for (size_t i = 0; i < record.data_len; i++) {
            sum ^= record.data[i];
        }
        CHECK(record.kind != 0 && record.kind != 6 && (sum | 1) != 0);
        OK(wt_experimental_sink_advance(sink));
    }
    known(wt_experimental_sink_get_stats(sink, &stats, sizeof stats));
}

static void describing(world *w, input *in) {
    union {
        wt_session_details session;
        wt_session_stats stats;
        wt_connection_stats connection;
        wt_pool_stats pool;
        wt_server_stats server;
        wt_request_details request;
    } out;
    wt_str name;
    wt_str value;
    wt_error error;
    uint64_t of = handle(w, in);
    /* An older program's struct is shorter. */
    size_t less = byte(in) % 9;
    known(wt_session_info(of, &out.session, sizeof out.session - less));
    known(wt_session_get_stats(of, &out.stats, sizeof out.stats - less));
    known(wt_session_get_connection_stats(of, &out.connection, sizeof out.connection - less));
    known(wt_engine_get_pool_stats(of, &out.pool, sizeof out.pool - less));
    known(wt_server_get_stats(of, &out.server, sizeof out.server - less));
    known(wt_request_info(of, &out.request, sizeof out.request - less));
    known(wt_request_header(of, byte(in), &name, &value));
    wt_label label = {text(in, 10), text(in, 10)};
    wt_str prefix = text(in, 10);
    gave(wt_server_prometheus(of, prefix.data, prefix.len, &label, byte(in) % 2, &error));
    known(error.code);
    wt_server_port(of);
    wt_stream_can_read(of);
    wt_stream_can_write(of);
}

static void sending(world *w, input *in) {
    wt_op op = 0;
    size_t sent = 9;
    wt_error error;
    uint64_t session = handle(w, in);
    wt_str data[3] = {text(in, 40), text(in, 40), text(in, 40)};
    wt_bytes items[3];
    size_t count = byte(in) % 4;
    for (int i = 0; i < 3; i++) {
        items[i] = (wt_bytes){data[i].data, data[i].len};
    }
    if (known(wt_session_try_send_datagrams(session, items, count, &sent)) == WT_OK) {
        CHECK(sent <= count);
    }
    submitted(w, 0, wt_session_send_datagrams(session, w->p.cq, items, count, 0, &op), &op);
    gave(wt_session_try_read_datagrams(session, (uint32_t)number(in), &error));
    known(error.code);
    wt_session targets[2] = {session, handle(w, in)};
    wt_status statuses[2];
    known(wt_server_mirror_datagram(handle(w, in), targets, count % 3, data[0].data, data[0].len,
                                    statuses, &sent));
}

static void releasing(world *w, input *in) {
    uint64_t of = handle(w, in);
    switch (byte(in) % 6) {
    case 0:
        known(wt_session_release(of));
        break;
    case 1:
        known(wt_stream_release(of));
        break;
    case 2:
        known(wt_server_release(of));
        break;
    case 3:
        known(wt_request_release(of));
        break;
    case 4:
        known(wt_experimental_sink_release(of));
        break;
    default:
        known(wt_cq_close(w->p.cq));
        break;
    }
}

static void step(world *w, input *in) {
    wt_op op = 0;
    wt_cq cq = w->p.cq;
    wt_str some;
    uint8_t what = byte(in) % 32;
    uint32_t n = what >= 10 && what <= 24 ? (uint32_t)number(in) : 0;
    uint64_t of = what >= 10 && what <= 27 ? handle(w, in) : 0;
    switch (what) {
    case 0:
        connecting(w, in);
        break;
    case 1:
        listening(w, in);
        break;
    case 2:
        updating(w, in);
        break;
    case 3:
        tickets(w, in);
        break;
    case 4:
        reflecting(w, in);
        break;
    case 5:
        sinking(w, in);
        break;
    case 6:
        sink_reading(w, in);
        break;
    case 7:
        describing(w, in);
        break;
    case 8:
        sending(w, in);
        break;
    case 9:
        releasing(w, in);
        break;
    case 10:
        submitted(w, 0, wt_server_accept(of, cq, n, &op), &op);
        break;
    case 11:
        submitted(w, 0, wt_request_accept(of, cq, n, &op), &op);
        break;
    case 12:
        known(wt_request_reject(of, n % 2 ? 403 + n % 3 : n));
        break;
    case 13:
        submitted(w, 0, wt_session_open_bidi(of, cq, n, 0, &op), &op);
        break;
    case 14:
        submitted(w, 0, wt_session_open_uni(of, cq, n, 0, &op), &op);
        break;
    case 15:
        submitted(w, 0, wt_session_accept_bidi(of, cq, n, &op), &op);
        break;
    case 16:
        submitted(w, 0, wt_session_accept_uni(of, cq, n, &op), &op);
        break;
    case 17:
        submitted(w, 0, wt_stream_read(of, cq, n, 0, &op), &op);
        break;
    case 18:
        some = text(in, 200);
        submitted(w, 0, wt_stream_write(of, cq, some.data, some.len, n, &op), &op);
        break;
    case 19:
        submitted(w, 0, wt_stream_finish(of, cq, n, &op), &op);
        break;
    case 20:
        known(wt_stream_reset(of, n));
        break;
    case 21:
        known(wt_stream_stop_sending(of, n));
        break;
    case 22:
        submitted(w, 0, wt_session_read_datagrams(of, cq, n, 0, &op), &op);
        break;
    case 23:
        some = text(in, 100);
        known(wt_session_close(of, n, some.data, some.len));
        break;
    case 24:
        submitted(w, 0, wt_server_close(of, cq, n, &op), &op);
        break;
    case 25:
        known(wt_session_drain(of));
        known(wt_session_go_away(of));
        break;
    case 26:
        submitted(w, 0, wt_session_closed(of, cq, 0, &op), &op);
        break;
    case 27:
        submitted(w, 0, wt_session_draining(of, cq, 0, &op), &op);
        break;
    case 28:
        submitted(w, 0, wt_engine_read_log(w->p.engine, cq, 0, &op), &op);
        break;
    case 29:
        known(wt_op_cancel(cq, w->ops[byte(in) % 8]));
        known(wt_op_cancel(cq, number(in)));
        break;
    default:
        collect(w, 0, what == 30 ? 0 : 2);
        break;
    }
}

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size);

int LLVMFuzzerTestOneInput(const uint8_t *data, size_t size) {
    world w = {0};
    input in = {data, size};
    uint8_t start = byte(&in);
    if (start % 2) {
        establish(&w.p);
        keep(&w, w.p.server);
        keep(&w, w.p.client);
        keep(&w, w.p.peer);
    } else {
        setup(&w.p);
    }
    if (start % 4 == 3) {
        OK(wt_session_open_bidi(w.p.client, w.p.cq, LIMIT_MS, 1, NULL));
        wt_stream stream = done_with(w.p.cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
        OK(wt_stream_write(stream, w.p.cq, TEXT("hello"), 1, NULL));
        done_with(w.p.cq, 1, WT_OK, WT_RESULT_NONE);
        keep(&w, stream);
    }
    OK(wt_cq_new(w.p.engine, 2, NULL, NULL, &w.spare));
    for (int steps = 0; in.left > 0 && steps < 200; steps++) {
        step(&w, &in);
    }

    /* However it went, the engine ends, and everything pending with it. */
    wt_op op = 0;
    submitted(&w, 1, wt_engine_shutdown(w.p.engine, w.spare, 2000, 0, &op), &op);
    CHECK(w.pending[1] == 1);
    for (int tries = 0; w.pending[1] > 0 && tries < 10; tries++) {
        collect(&w, 1, 1000);
    }
    CHECK(w.pending[1] == 0);
    for (int tries = 0; w.pending[0] > 0 && tries < 50; tries++) {
        collect(&w, 0, 100);
    }
    CHECK(w.pending[0] == 0);
    for (size_t i = 0; i < HANDLES; i++) {
        known(wt_session_release(w.handles[i]));
        known(wt_stream_release(w.handles[i]));
        known(wt_server_release(w.handles[i]));
        known(wt_request_release(w.handles[i]));
        known(wt_experimental_sink_release(w.handles[i]));
    }
    OK(wt_cq_release(w.p.cq));
    OK(wt_cq_release(w.spare));
    OK(wt_engine_release(w.p.engine));
    return 0;
}
