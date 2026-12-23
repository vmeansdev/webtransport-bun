/* What the conformance scenarios share. */
#ifndef HARNESS_H
#define HARNESS_H

#include "webtransport.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Long enough for a loaded machine; a scenario that needs it has failed. */
#define LIMIT_MS 10000

#define CHECK(condition)                                                       \
    do {                                                                       \
        if (!(condition)) {                                                    \
            fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #condition);    \
            exit(1);                                                           \
        }                                                                      \
    } while (0)
#define EXPECT(status, wanted) expect_at(__FILE__, __LINE__, #status, status, wanted)
#define OK(status) EXPECT(status, WT_OK)
#define TEXT(literal) ((const uint8_t *)(literal)), (sizeof(literal) - 1)

static inline void expect_at(const char *file, int line, const char *what,
                             wt_status got, wt_status wanted) {
    if (got != wanted) {
        fprintf(stderr, "%s:%d: %s is %d, not %d\n", file, line, what, got, wanted);
        exit(1);
    }
}

static inline wt_str str(const char *text) {
    wt_str own = {(const uint8_t *)text, strlen(text)};
    return own;
}

/* An engine, its queue, and a server with one session to itself. */
typedef struct {
    wt_engine engine;
    wt_cq cq;
    wt_server server;
    wt_session client;
    wt_session peer;
} pair;

/* Where a scenario waits, for the message when it fails there. */
typedef struct {
    const char *file;
    int line;
} place;
#define HERE ((place){__FILE__, __LINE__})

/* The next completion; the ones below also say which it has to be. */
#define next(cq) next_at(HERE, cq)
#define done(cq, op, status, kind) done_at(HERE, cq, op, status, kind)
#define done_with(cq, user, status, kind) done_with_at(HERE, cq, user, status, kind)
wt_completion next_at(place at, wt_cq cq);
wt_completion done_at(place at, wt_cq cq, wt_op op, wt_status status, uint32_t kind);
wt_completion done_with_at(place at, wt_cq cq, uint64_t user, wt_status status, uint32_t kind);

void setup(pair *p);
wt_server listen_on(pair *p, const wt_server_config *config);
void development(wt_server_config *config);
wt_op connect_to(pair *p, wt_server server, const char *path,
                 const wt_client_config *config, uint64_t user);
void insecure(wt_client_config *config);
wt_session session_with(pair *p, wt_server server, const wt_client_config *config,
                        wt_session *peer);
void establish(pair *p);
void teardown(pair *p);
int same(const wt_buf *buf, size_t index, const char *text);

/* The groups of scenarios. */
void test_calls(void);
void test_sessions(void);
void test_datagrams(void);
void test_streams(void);
void test_requests(void);
void test_certificates(void);
void test_endings(void);
void test_threads(void);
void test_deployment(void);
void test_experimental(void);
void test_bounds(void);

#endif
