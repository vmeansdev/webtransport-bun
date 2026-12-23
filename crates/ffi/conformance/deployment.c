/* Load balancing, shared ports, 0-RTT with moved tickets, and the mirror. */
#include "harness.h"

static wt_status listening(pair *p, const wt_server_config *config) {
    wt_op op;
    wt_error error;
    return wt_server_listen(p->engine, p->cq, config, 0, &op, &error);
}

static void load_balancer_ids(void) {
    static const uint8_t id[4] = {1, 2, 3, 4};
    pair p;
    wt_server_config server;
    wt_client_config client;
    wt_quic_lb_config lb;
    setup(&p);
    development(&server);
    insecure(&client);
    memset(&lb, 0, sizeof lb);
    lb.struct_size = sizeof lb;
    lb.server_id = id;
    lb.server_id_len = sizeof id;
    lb.nonce_len = 6;
    server.quic_lb = &lb;
    lb.config_rotation = 256;
    EXPECT(listening(&p, &server), WT_E_INVALID_ARGUMENT);
    lb.config_rotation = 7;
    EXPECT(listening(&p, &server), WT_E_INVALID_ARGUMENT);
    lb.config_rotation = 1;
    lb.nonce_len = 1;
    EXPECT(listening(&p, &server), WT_E_INVALID_ARGUMENT);
    lb.nonce_len = 6;
    p.server = listen_on(&p, &server);
    p.client = session_with(&p, p.server, &client, &p.peer);
    teardown(&p);
}

static void shared_port(void) {
    pair p;
    wt_op op;
    wt_error error;
    wt_server_config server;
    wt_steering_config steering;
    setup(&p);
    development(&server);
    p.server = listen_on(&p, &server);
    server.port = (uint16_t)wt_server_port(p.server);
    OK(listening(&p, &server));
    CHECK(next(p.cq).error.code != WT_OK);
    OK(wt_server_close(p.server, p.cq, 0, &op));
    done(p.cq, op, WT_OK, WT_RESULT_NONE);
    OK(wt_server_release(p.server));
    p.server = 0;

    server.reuse_port = 1;
#ifndef _WIN32
    p.server = listen_on(&p, &server);
    OK(wt_server_release(listen_on(&p, &server)));
#endif

    /* Refused at the call or by the listen, by platform and privilege. */
    memset(&steering, 0, sizeof steering);
    steering.struct_size = sizeof steering;
    steering.sock_array_pin_path = str("/sys/fs/bpf/webtransport-none");
    server.steering = &steering;
    if (wt_server_listen(p.engine, p.cq, &server, 0, &op, &error) == WT_OK) {
        CHECK(next(p.cq).error.code != WT_OK);
    } else {
        CHECK(error.detail[0] != 0);
    }
    server.reuse_port = 0;
    CHECK(listening(&p, &server) != WT_OK);
    teardown(&p);
}

/* Closes a session once it exchanged data, by when its ticket has come. */
static void once(pair *p, const wt_client_config *client, uint32_t zero_rtt) {
    static const wt_bytes item = {(const uint8_t *)"x", 1};
    wt_session peer;
    wt_session_details info;
    wt_session session = session_with(p, p->server, client, &peer);
    OK(wt_session_send_datagrams(peer, p->cq, &item, 1, 1, NULL));
    done_with(p->cq, 1, WT_OK, WT_RESULT_NONE);
    OK(wt_session_read_datagrams(session, p->cq, 1, 2, NULL));
    wt_buf_release(done_with(p->cq, 2, WT_OK, WT_RESULT_BUFFER).buf);
    OK(wt_session_info(session, &info, sizeof info));
    EXPECT((wt_status)info.zero_rtt, (wt_status)zero_rtt);
    OK(wt_session_release(session));
    OK(wt_session_release(peer));
}

/* The request of early data says so, unless the server waits for the end of
 * the handshake, and a server that lost its keys refuses it. */
static void early_requests(void) {
    pair p;
    wt_server_config server;
    wt_client_config client;
    wt_request_details details;
    setup(&p);
    development(&server);
    insecure(&client);
    server.early_data = WT_EARLY_DATA_IMMEDIATE;
    client.enable_0rtt = 1;
    p.server = listen_on(&p, &server);
    once(&p, &client, WT_ZERO_RTT_OFF);
    OK(wt_server_accept(p.server, p.cq, 1, NULL));
    connect_to(&p, p.server, "/", &client, 2);
    wt_request request = done_with(p.cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_request_info(request, &details, sizeof details));
    CHECK(details.early_data == 1);
    OK(wt_request_reject(request, WT_REJECT_FORBIDDEN));
    OK(wt_request_release(request));
    wt_completion refused = next(p.cq);
    CHECK(refused.user_data == 2 && refused.error.code != WT_OK);
    once(&p, &client, WT_ZERO_RTT_CONFIRMED);

    server.port = (uint16_t)wt_server_port(p.server);
    OK(wt_server_close(p.server, p.cq, 3, NULL));
    done_with(p.cq, 3, WT_OK, WT_RESULT_NONE);
    OK(wt_server_release(p.server));
    p.server = listen_on(&p, &server);
    once(&p, &client, WT_ZERO_RTT_REFUSED);
    teardown(&p);
}

static void moved_tickets(void) {
    pair p;
    uint8_t imported = 9;
    size_t len;
    wt_error error;
    wt_buf *token;
    wt_buf *none;
    wt_server_config server;
    wt_client_config client;
    setup(&p);
    development(&server);
    insecure(&client);
    server.early_data = WT_EARLY_DATA_CONFIRMED;
    client.enable_0rtt = 1;
    p.server = listen_on(&p, &server);
    none = wt_engine_export_tickets(p.engine, client.trust, NULL, 0, &error);
    OK(error.code);
    CHECK(none == NULL);
    once(&p, &client, WT_ZERO_RTT_OFF);
    once(&p, &client, WT_ZERO_RTT_CONFIRMED);

    token = wt_engine_export_tickets(p.engine, client.trust, NULL, 0, &error);
    OK(error.code);
    CHECK(token != NULL);
    once(&p, &client, WT_ZERO_RTT_OFF);
    none = wt_engine_export_tickets(p.engine, client.trust, NULL, 0, &error);
    OK(error.code);
    wt_buf_release(none);

    const uint8_t *text = wt_buf_item(token, 0, &len);
    OK(wt_engine_import_tickets(p.engine, client.trust, text, len, &imported, &error));
    CHECK(imported == 1);
    once(&p, &client, WT_ZERO_RTT_CONFIRMED);
    OK(wt_engine_import_tickets(p.engine, client.trust, text, len, &imported, &error));
    CHECK(imported == 0);
    wt_buf_release(token);
    CHECK(!wt_engine_export_tickets(p.engine, client.trust, TEXT("not a name"), &error));
    EXPECT(error.code, WT_E_INVALID_ARGUMENT);
    teardown(&p);
}

static void mirror(void) {
    pair p;
    wt_client_config client;
    wt_session gone_peer;
    size_t sent = 99;
    wt_status statuses[4];
    establish(&p);
    insecure(&client);
    wt_session gone = session_with(&p, p.server, &client, &gone_peer);
    OK(wt_session_close(gone_peer, 0, NULL, 0));
    /* A client's session is not one of the server's. */
    const wt_session targets[4] = {p.peer, gone_peer, p.client, 12345};
    OK(wt_server_mirror_datagram(p.server, targets, 4, TEXT("all"), statuses, &sent));
    CHECK(sent == 1);
    EXPECT(statuses[0], WT_OK);
    EXPECT(statuses[1], WT_E_SESSION_CLOSED);
    EXPECT(statuses[2], WT_E_SESSION_CLOSED);
    EXPECT(statuses[3], WT_E_INVALID_HANDLE);
    OK(wt_session_read_datagrams(p.client, p.cq, 1, 1, NULL));
    wt_buf *buf = done_with(p.cq, 1, WT_OK, WT_RESULT_BUFFER).buf;
    CHECK(same(buf, 0, "all"));
    wt_buf_release(buf);
    OK(wt_server_mirror_datagram(p.server, NULL, 0, TEXT("all"), NULL, &sent));
    CHECK(sent == 0);
    EXPECT(wt_server_mirror_datagram(p.server, targets, WT_DATAGRAM_MIRROR_MAX + 1, TEXT("all"),
                                     statuses, &sent),
           WT_E_INVALID_ARGUMENT);
    OK(wt_session_release(gone));
    OK(wt_session_release(gone_peer));
    teardown(&p);
}

void test_deployment(void) {
    load_balancer_ids();
    shared_port();
    moved_tickets();
    early_requests();
    mirror();
}
