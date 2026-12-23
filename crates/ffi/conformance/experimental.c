/* What webtransport_experimental.h declares. */
#include "harness.h"
#include "webtransport_experimental.h"

static void ping(pair *p) {
    static const wt_bytes item = {(const uint8_t *)"ping", 4};
    size_t sent;
    OK(wt_session_try_send_datagrams(p->client, &item, 1, &sent));
}

/* The client's end of a stream the server writes on. */
static wt_stream stream_from_peer(pair *p, wt_stream *writer) {
    OK(wt_session_open_uni(p->peer, p->cq, 5000, 1, NULL));
    *writer = done_with(p->cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_stream_write(*writer, p->cq, TEXT("\x07six"), 2, NULL));
    done_with(p->cq, 2, WT_OK, WT_RESULT_NONE);
    OK(wt_session_accept_uni(p->client, p->cq, 3, NULL));
    return done_with(p->cq, 3, WT_OK, WT_RESULT_HANDLE).handle;
}

static wt_experimental_sink_record record(pair *p, wt_experimental_sink sink) {
    wt_experimental_sink_record record;
    wt_completion none;
    wt_cq empty;
    wt_status status;
    int tries = 0;
    OK(wt_cq_new(p->engine, 8, NULL, NULL, &empty));
    while ((status = wt_experimental_sink_peek(sink, &record)) == WT_E_WOULD_BLOCK) {
        CHECK(++tries < 10000);
        CHECK(wt_cq_wait(empty, &none, sizeof none, 1, 1) == 0);
    }
    OK(wt_cq_release(empty));
    OK(status);
    return record;
}

static void sink(void) {
    pair p;
    wt_error error;
    wt_stream writer;
    wt_experimental_sink sink;
    wt_experimental_sink_stats stats;
    wt_experimental_sink_options options;
    establish(&p);
    wt_stream stream = stream_from_peer(&p, &writer);
    wt_experimental_sink_options_init(&options);
    options.capacity = 100000;
    EXPECT(wt_experimental_stream_open_sink(stream, &options, &sink, &error), WT_E_EXPERIMENTAL);
    CHECK(strstr(error.detail, "E_SINK_BAD_OPTIONS") != NULL);
    EXPECT(wt_experimental_stream_open_sink(writer, NULL, &sink, &error), WT_E_INVALID_ARGUMENT);
    options.capacity = 1u << 16;
    options.framing = 1;
    options.header_size = options.length_width = 1;
    options.max_message_size = 255;
    OK(wt_experimental_stream_open_sink(stream, &options, &sink, &error));
    EXPECT(wt_experimental_stream_open_sink(stream, &options, &sink, &error), WT_E_EXPERIMENTAL);

    /* The rest of the message, and one more. */
    OK(wt_stream_write(writer, p.cq, TEXT("ty!\x03no"), 1, NULL));
    done_with(p.cq, 1, WT_OK, WT_RESULT_NONE);
    OK(wt_stream_finish(writer, p.cq, 2, NULL));
    wt_experimental_sink_record first = record(&p, sink);
    CHECK(first.kind == WT_SINK_MESSAGE && first.data_len == 7 && first.stream_offset == 0);
    CHECK(memcmp(first.data, "\x07sixty!", 7) == 0);
    CHECK(record(&p, sink).data == first.data);
    OK(wt_experimental_sink_advance(sink));
    first = record(&p, sink);
    CHECK(first.data_len == 3 && first.stream_offset == 7 && first.timestamp_ns != 0);
    OK(wt_experimental_sink_advance(sink));
    CHECK(record(&p, sink).kind == WT_SINK_EOF);
    OK(wt_experimental_sink_advance(sink));
    EXPECT(wt_experimental_sink_peek(sink, &first), WT_E_QUEUE_CLOSED);
    EXPECT(wt_experimental_sink_advance(sink), WT_E_WOULD_BLOCK);
    OK(wt_experimental_sink_get_stats(sink, &stats, sizeof stats));
    CHECK(stats.bytes_in == 10 && stats.dropped_records == 0 && stats.high_water > 0);
    done_with(p.cq, 2, WT_OK, WT_RESULT_NONE);
    OK(wt_stream_release(stream));
    OK(wt_stream_release(writer));
    OK(wt_experimental_sink_release(sink));
    EXPECT(wt_experimental_sink_peek(sink, &first), WT_E_INVALID_HANDLE);

    /* Released while the peer still sends. */
    stream = stream_from_peer(&p, &writer);
    OK(wt_experimental_stream_open_sink(stream, NULL, &sink, &error));
    CHECK(record(&p, sink).kind == WT_SINK_DATA);
    OK(wt_stream_release(stream));
    OK(wt_experimental_sink_release(sink));
    OK(wt_stream_release(writer));
    teardown(&p);
}

/* A ring nobody reads holds the sender up, or loses the newest records. */
static void full_sink(uint8_t drop_newest) {
    enum { CHUNK = 65536, CHUNKS = 64 };
    static uint8_t chunk[CHUNK];
    pair p;
    wt_op op;
    wt_error error;
    wt_stream writer;
    wt_experimental_sink sink;
    wt_experimental_sink_stats stats;
    wt_experimental_sink_options options;
    size_t written = 4;
    establish(&p);
    wt_stream stream = stream_from_peer(&p, &writer);
    wt_experimental_sink_options_init(&options);
    options.capacity = 1u << 16;
    options.drop_newest = drop_newest;
    OK(wt_experimental_stream_open_sink(stream, &options, &sink, &error));
    for (int i = 0; i < CHUNKS; i++) {
        wt_completion one;
        OK(wt_stream_write(writer, p.cq, chunk, CHUNK, 1, &op));
        if (wt_cq_wait(p.cq, &one, sizeof one, 1, drop_newest ? LIMIT_MS : 300) == 0) {
            break;
        }
        OK(one.error.code);
        written += CHUNK;
    }
    if (drop_newest) {
        CHECK(written == 4 + (size_t)CHUNK * CHUNKS);
        OK(wt_stream_finish(writer, p.cq, 2, NULL));
        done_with(p.cq, 2, WT_OK, WT_RESULT_NONE);
        /* The peer has it all before the sink has read it all. */
        do {
            wt_completion none;
            CHECK(wt_cq_wait(p.cq, &none, sizeof none, 1, 1) == 0);
            OK(wt_experimental_sink_get_stats(sink, &stats, sizeof stats));
        } while (stats.bytes_in < written);
        CHECK(stats.bytes_in == written && stats.dropped_records > 0);
        size_t kept = 0;
        wt_experimental_sink_record one = record(&p, sink);
        for (; one.kind != WT_SINK_EOF; one = record(&p, sink)) {
            kept += one.kind == WT_SINK_DATA ? one.data_len : 0;
            OK(wt_experimental_sink_advance(sink));
        }
        CHECK(kept > 0 && kept + stats.dropped_bytes == written);
    } else {
        CHECK(written < 4 + (size_t)CHUNK * CHUNKS);
        OK(wt_experimental_sink_get_stats(sink, &stats, sizeof stats));
        CHECK(stats.dropped_records == 0 && stats.high_water <= options.capacity);
        /* The write goes on once somebody reads. */
        wt_completion one;
        while (wt_cq_wait(p.cq, &one, sizeof one, 1, 0) == 0) {
            if (wt_experimental_sink_peek(sink, &(wt_experimental_sink_record){0}) == WT_OK) {
                OK(wt_experimental_sink_advance(sink));
            }
        }
        OK(one.error.code);
    }
    OK(wt_experimental_sink_release(sink));
    OK(wt_stream_release(stream));
    OK(wt_stream_release(writer));
    teardown(&p);
}

static void reflector(void) {
    static const uint8_t head[2] = {'p', 'i'};
    pair p;
    wt_error error;
    wt_experimental_reflect_match match = {0, 0, head, sizeof head};
    wt_experimental_reflect_edit edits[2] = {{WT_REFLECT_SET, 1, 0, 0, 'o'},
                                             {WT_REFLECT_COPY, 2, 3, 1, 0}};
    wt_experimental_reflect_rule rule;
    memset(&rule, 0, sizeof rule);
    rule.struct_size = sizeof rule;
    rule.min_length = 4;
    rule.reply_length = 5;
    rule.matches = &match;
    rule.match_count = 1;
    rule.edits = edits;
    rule.edit_count = 2;
    establish(&p);
    EXPECT(wt_experimental_server_set_reflector(p.server, &rule, &error), WT_E_INVALID_ARGUMENT);
    CHECK(error.detail[0] != 0);
    rule.reply_length = 4;
    edits[1].kind = 9;
    EXPECT(wt_experimental_server_set_reflector(p.server, &rule, &error), WT_E_INVALID_ARGUMENT);
    edits[1].kind = WT_REFLECT_COPY;
    OK(wt_experimental_server_set_reflector(p.server, &rule, &error));
    ping(&p);
    OK(wt_session_read_datagrams(p.client, p.cq, 1, 1, NULL));
    wt_buf *buf = done_with(p.cq, 1, WT_OK, WT_RESULT_BUFFER).buf;
    CHECK(same(buf, 0, "pogg"));
    wt_buf_release(buf);
    OK(wt_experimental_server_set_reflector(p.server, NULL, &error));
    ping(&p);
    OK(wt_session_read_datagrams(p.peer, p.cq, 1, 2, NULL));
    wt_buf_release(done_with(p.cq, 2, WT_OK, WT_RESULT_BUFFER).buf);
    teardown(&p);
}

static void pacer(void) {
    pair p;
    wt_op op;
    wt_error error;
    wt_buf *stats;
    wt_server_config config;
    wt_client_config client;
    wt_experimental_pacer pacer;
    wt_experimental_mirror_report reports[4];
    wt_session_details info;
    wt_session gone_peer;
    wt_status statuses[3];
    size_t count = 9;
    setup(&p);
    development(&config);
    insecure(&client);
    wt_experimental_pacer_init(&pacer);
    EXPECT(wt_experimental_server_listen_paced(p.engine, p.cq, &config, &pacer, 0, &op, &error),
           WT_E_INVALID_ARGUMENT);
    pacer.rate = 10000;
    OK(wt_experimental_server_listen_paced(p.engine, p.cq, &config, &pacer, 0, &op, &error));
    p.server = done(p.cq, op, WT_OK, WT_RESULT_HANDLE).handle;
    p.client = session_with(&p, p.server, &client, &p.peer);
    wt_session gone = session_with(&p, p.server, &client, &gone_peer);
    OK(wt_session_info(gone_peer, &info, sizeof info));
    OK(wt_session_close(gone_peer, 0, NULL, 0));
    uint32_t mark = wt_experimental_pacer_mark();
    CHECK(mark != 0);
    const wt_session targets[3] = {gone_peer, 77, p.peer};
    OK(wt_experimental_server_mirror_datagram_paced(p.server, targets, 3, TEXT("paced"), statuses,
                                                    &count));
    CHECK(count == 2);
    EXPECT(statuses[0], WT_OK);
    EXPECT(statuses[1], WT_E_INVALID_HANDLE);
    EXPECT(statuses[2], WT_OK);
    OK(wt_session_read_datagrams(p.client, p.cq, 1, 1, NULL));
    wt_buf *buf = done_with(p.cq, 1, WT_OK, WT_RESULT_BUFFER).buf;
    CHECK(same(buf, 0, "paced"));
    wt_buf_release(buf);
    /* It was sent after the failure was noted. */
    OK(wt_experimental_server_mirror_reports(p.server, reports, 4, &count));
    CHECK(count == 1 && strcmp(reports[0].session_id, info.id) == 0);
    EXPECT(reports[0].status, WT_E_SESSION_CLOSED);
    stats = wt_experimental_pacer_stats(mark);
    CHECK(wt_buf_count(stats) == 1 && wt_buf_size(stats) > 2);
    wt_buf_release(stats);
    OK(wt_session_release(gone));
    OK(wt_session_release(gone_peer));
    teardown(&p);
}

static void process(void) {
    wt_buf *out;
    wt_error error;
    EXPECT(wt_experimental_set_knob(TEXT("WEBTRANSPORT_NATIVE_ACK_CADANCE"), TEXT("1"), &error),
           WT_E_INVALID_ARGUMENT);
    CHECK(strstr(error.detail, "CADANCE") != NULL);
    OK(wt_experimental_set_knob(TEXT("WEBTRANSPORT_NATIVE_SEND_PATH_DIAGNOSTICS"), TEXT("maybe"),
                                &error));
    out = wt_experimental_send_path_diagnostics(NULL, 0, &error);
    CHECK(wt_buf_size(out) > 2);
    wt_buf_release(out);
    CHECK(wt_experimental_send_path_diagnostics(TEXT("lunch"), &error) == NULL);
    EXPECT(error.code, WT_E_INVALID_ARGUMENT);
    /* The knob's value is no good, and somebody should know. */
    out = wt_experimental_read_reports();
    CHECK(out != NULL && wt_buf_count(out) >= 1);
    wt_buf_release(out);
    out = wt_experimental_read_reports();
    CHECK(out == NULL);
}

void test_experimental(void) {
    process();
    sink();
    full_sink(0);
    full_sink(1);
    reflector();
    pacer();
}
