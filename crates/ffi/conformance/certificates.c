/* Trust, pins, names and rotation, with certificates the runner made. */
#include "harness.h"

static char *file(const char *name) {
    char path[1024];
    const char *directory = getenv("WT_CERTS");
    CHECK(directory != NULL);
    snprintf(path, sizeof path, "%s/%s", directory, name);
    FILE *from = fopen(path, "rb");
    CHECK(from != NULL);
    char *text = calloc(1, 65536);
    CHECK(text != NULL && fread(text, 1, 65535, from) > 0);
    fclose(from);
    return text;
}

static wt_status attempt(pair *p, const wt_client_config *client) {
    OK(wt_server_accept(p->server, p->cq, 1, NULL));
    connect_to(p, p->server, "/", client, 2);
    wt_completion one = next(p->cq);
    if (one.user_data == 2) {
        CHECK(one.error.code != WT_OK);
        /* The accept is still waiting; the next attempt gets a new one. */
        CHECK(wt_server_accept(p->server, p->cq, 3, NULL) == WT_OK);
        return one.error.code;
    }
    OK(wt_request_accept(one.handle, p->cq, 4, NULL));
    OK(wt_request_release(one.handle));
    OK(wt_session_release(next(p->cq).handle));
    OK(wt_session_release(next(p->cq).handle));
    return WT_OK;
}

/* Each attempt has its own server, as a refused one leaves an accept behind. */
static wt_status with(const wt_server_config *server, const wt_client_config *client) {
    pair p;
    setup(&p);
    p.server = listen_on(&p, server);
    wt_status status = attempt(&p, client);
    OK(wt_cq_release(p.cq));
    OK(wt_server_release(p.server));
    OK(wt_engine_release(p.engine));
    return status;
}

static void trust(void) {
    char *cert = file("one.pem");
    char *key = file("one.key");
    char *other = file("two.pem");
    char *pin = file("one.sha256");
    uint8_t wrong[32] = {0};
    wt_server_config server;
    wt_client_config client;
    wt_client_trust anchor;
    wt_server_config_init(&server);
    server.host = str("127.0.0.1");
    server.cert_pem = str(cert);
    server.key_pem = str(key);
    wt_client_config_init(&client);
    CHECK(with(&server, &client) == WT_E_TLS);
    client.trust = &anchor;
    wt_client_trust_init(&anchor);
    anchor.trust = WT_TRUST_CA;
    anchor.ca_pem = str(cert);
    OK(with(&server, &client));
    anchor.ca_pem = str(other);
    CHECK(with(&server, &client) == WT_E_TLS);

    wt_client_trust_init(&anchor);
    anchor.trust = WT_TRUST_PINNED;
    anchor.certificate_hashes = (const uint8_t *)pin;
    anchor.certificate_hash_count = 1;
    OK(with(&server, &client));
    anchor.certificate_hashes = wrong;
    CHECK(with(&server, &client) == WT_E_TLS);
    free(cert);
    free(key);
    free(other);
    free(pin);
}

static void rotation(void) {
    char *cert = file("one.pem");
    char *key = file("one.key");
    char *next_cert = file("two.pem");
    char *next_key = file("two.key");
    pair p;
    wt_error error;
    wt_tls_update update;
    wt_server_stats stats;
    wt_server_config server;
    wt_client_config client;
    wt_client_trust anchor;
    setup(&p);
    wt_server_config_init(&server);
    server.host = str("127.0.0.1");
    server.cert_pem = str(cert);
    server.key_pem = str(key);
    p.server = listen_on(&p, &server);
    wt_client_config_init(&client);
    wt_client_trust_init(&anchor);
    client.trust = &anchor;
    anchor.trust = WT_TRUST_CA;
    anchor.ca_pem = str(next_cert);
    client.server_name = str("two.test");

    /* The name gets a certificate of its own; the default one stays. */
    const wt_sni_cert named = {str("two.test"), str(next_cert), str(next_key)};
    wt_tls_update_init(&update);
    update.sni_certs = &named;
    update.sni_cert_count = 1;
    OK(wt_server_update_tls(p.server, &update, &error));
    OK(attempt(&p, &client));
    OK(wt_server_get_stats(p.server, &stats, sizeof stats));
    CHECK(stats.sni_cert_selections == 1);

    /* An update is made as a whole: its broken half undoes the other. */
    const wt_str gone = str("two.test");
    wt_tls_update_init(&update);
    update.remove_names = &gone;
    update.remove_name_count = 1;
    update.cert_pem = str("not a certificate");
    update.key_pem = str("not a key");
    EXPECT(wt_server_update_tls(p.server, &update, &error), WT_E_TLS);
    CHECK(error.detail[0] != 0);
    OK(attempt(&p, &client));

    update.replace_sni = 1;
    EXPECT(wt_server_update_tls(p.server, &update, &error), WT_E_INVALID_ARGUMENT);
    wt_tls_update_init(&update);
    update.cert_pem = str(next_cert);
    update.key_pem = str(next_key);
    update.replace_sni = 1;
    OK(wt_server_update_tls(p.server, &update, &error));
    OK(attempt(&p, &client));
    free(cert);
    free(key);
    free(next_cert);
    free(next_key);
    teardown(&p);
}

void test_certificates(void) {
    trust();
    rotation();
}
