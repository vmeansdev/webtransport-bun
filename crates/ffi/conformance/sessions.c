/* What a session says about itself, and how it ends. */
#include "harness.h"

static void info_and_stats(void) {
    pair p;
    wt_session_details client;
    wt_session_details peer;
    wt_session_stats stats;
    wt_connection_stats quic;
    wt_server_stats server;
    uint8_t old[40];
    wt_buf *text;
    size_t len;
    const wt_label label = {str("zone"), str("a\"b")};
    establish(&p);
    OK(wt_session_info(p.client, &client, sizeof client));
    OK(wt_session_info(p.peer, &peer, sizeof peer));
    CHECK(client.closed == 0 && client.max_datagram_size > 1000);
    CHECK(client.peer_port == wt_server_port(p.server));
    CHECK(strcmp(client.peer_ip, "127.0.0.1") == 0);
    CHECK(strcmp(peer.peer_ip, "127.0.0.1") == 0 && peer.peer_port != 0);
    CHECK(client.id[0] != 0 && peer.id[0] != 0);
    CHECK(client.zero_rtt == WT_ZERO_RTT_OFF);

    /* A caller built when the struct was shorter gets what it has room for. */
    memset(old, 0xaa, sizeof old);
    OK(wt_session_get_stats(p.client, (wt_session_stats *)(void *)old, 16));
    CHECK(old[15] == 0 && old[16] == 0xaa);
    EXPECT(wt_session_get_stats(p.client, NULL, sizeof stats), WT_E_INVALID_ARGUMENT);

    OK(wt_session_get_stats(p.client, &stats, sizeof stats));
    CHECK(stats.datagrams_out == 0);
    OK(wt_session_get_connection_stats(p.client, &quic, sizeof quic));
    CHECK(quic.packets_sent > 0 && quic.bytes_received > 0);
    OK(wt_server_get_stats(p.server, &server, sizeof server));
    CHECK(server.sessions_active == 1 && server.handshake_latency.count == 1);

    text = wt_server_prometheus(p.server, NULL, 0, &label, 1, NULL);
    CHECK(text != NULL);
    CHECK(wt_buf_count(text) == 1);
    const char *body = (const char *)wt_buf_item(text, 0, &len);
    CHECK(len > 1000 && strncmp(body, "# HELP webtransport_", 20) == 0);
    wt_buf_release(text);

    OK(wt_session_close(p.client, 0, NULL, 0));
    EXPECT(wt_session_get_connection_stats(p.client, &quic, sizeof quic), WT_E_SESSION_CLOSED);
    teardown(&p);
}

static void close_with_reason(void) {
    pair p;
    wt_completion one;
    char *too_long = calloc(1025, 1);
    CHECK(too_long != NULL);
    establish(&p);
    memset(too_long, 'x', 1025);
    EXPECT(wt_session_close(p.client, 1, (const uint8_t *)too_long, 1025), WT_E_INVALID_ARGUMENT);
    free(too_long);
    OK(wt_session_closed(p.peer, p.cq, 1, NULL));
    OK(wt_session_close(p.client, 77, TEXT("enough")));
    OK(wt_session_close(p.client, 78, TEXT("too late")));
    one = done_with(p.cq, 1, WT_OK, WT_RESULT_CLOSED);
    CHECK(one.error.flags & WT_ERROR_HAS_SESSION_CODE);
    CHECK(one.error.session_code == 77 && same(one.buf, 0, "enough"));
    wt_buf_release(one.buf);
    OK(wt_session_closed(p.client, p.cq, 2, NULL));
    one = done_with(p.cq, 2, WT_OK, WT_RESULT_CLOSED);
    CHECK(one.error.session_code == 77);
    wt_buf_release(one.buf);
    teardown(&p);
}

static void release_closes(void) {
    pair p;
    wt_completion one;
    establish(&p);
    OK(wt_session_closed(p.peer, p.cq, 1, NULL));
    OK(wt_session_release(p.client));
    p.client = 0;
    one = done_with(p.cq, 1, WT_OK, WT_RESULT_CLOSED);
    CHECK(one.error.session_code == 0);
    wt_buf_release(one.buf);
    teardown(&p);
}

static void drain(void) {
    pair p;
    wt_session_details info;
    establish(&p);
    OK(wt_session_draining(p.client, p.cq, 1, NULL));
    OK(wt_session_drain(p.peer));
    done_with(p.cq, 1, WT_OK, WT_RESULT_NONE);
    OK(wt_session_info(p.client, &info, sizeof info));
    CHECK(info.closed == 0);
    OK(wt_session_go_away(p.peer));
    EXPECT(wt_session_go_away(p.client), WT_E_UNSUPPORTED_ARGUMENT);
    teardown(&p);
}

/* Pooled sessions share one connection; closing one leaves the other. */
static void pooling(void) {
    pair p;
    wt_server_config server;
    wt_client_config client;
    wt_session peers[2];
    wt_session_details one;
    wt_session_details two;
    setup(&p);
    development(&server);
    insecure(&client);
    client.allow_pooling = 1;
    p.server = listen_on(&p, &server);
    p.client = session_with(&p, p.server, &client, &peers[0]);
    wt_session second = session_with(&p, p.server, &client, &peers[1]);
    OK(wt_session_info(peers[0], &one, sizeof one));
    OK(wt_session_info(peers[1], &two, sizeof two));
    CHECK(one.peer_port == two.peer_port);
    wt_pool_stats pool;
    OK(wt_engine_get_pool_stats(p.engine, &pool, sizeof pool));
    CHECK(pool.hits == 1 && pool.misses == 1 && pool.evicted_broken == 0);
    OK(wt_session_closed(peers[1], p.cq, 1, NULL));
    OK(wt_session_release(second));
    wt_completion over = done_with(p.cq, 1, WT_OK, WT_RESULT_CLOSED);
    wt_buf_release(over.buf);
    OK(wt_session_info(p.client, &one, sizeof one));
    CHECK(one.closed == 0);
    OK(wt_session_release(peers[1]));
    p.peer = peers[0];
    teardown(&p);
}

void test_sessions(void) {
    info_and_stats();
    close_with_reason();
    release_closes();
    drain();
    pooling();
}
