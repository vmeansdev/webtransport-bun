/*
 * One side of the interoperability test with the Bun package; the other is
 * scripts/test-c-interop.ts. Both sides of a run have the same two roles.
 *
 *   peer serve CERT KEY     prints its port and answers until asked for /end
 *   peer connect URL HASH   makes every request below and checks the answers
 *
 * The one who answers sends datagrams and streams back. A stream both ways
 * that starts with "reset N" is reset with that code, and one with "stop N"
 * is told to stop. A one-way "close N reason" closes the session.
 */
#include "../conformance/harness.h"

#define PIECE 65536
#define BULK (2 * 1024 * 1024)

enum {
    LISTEN = 1, REQUEST, ADMIT, CLOSED, DATAGRAMS, BIDI, UNI, OPEN, READ, WRITE, FINISH,
    IGNORE, STOP
};

/* What a pending operation of the answering side is about. */
typedef struct {
    int what;
    wt_session session;
    wt_stream in;
    wt_stream out;
    int seen;
} task;

static uint64_t about(int what, wt_session session, wt_stream in, wt_stream out, int seen) {
    task *t = malloc(sizeof *t);
    CHECK(t != NULL);
    *t = (task){what, session, in, out, seen};
    return (uint64_t)(uintptr_t)t;
}

static uint8_t *file(const char *path, size_t *len) {
    static uint8_t data[2][8192];
    static int used;
    FILE *f = fopen(path, "rb");
    CHECK(f != NULL && used < 2);
    *len = fread(data[used], 1, sizeof data[used], f);
    fclose(f);
    return data[used++];
}

static void listen_again(wt_cq cq, wt_session s, int what) {
    uint64_t user = about(what, s, 0, 0, 0);
    wt_status status = what == DATAGRAMS ? wt_session_read_datagrams(s, cq, 64, user, NULL)
                       : what == BIDI    ? wt_session_accept_bidi(s, cq, user, NULL)
                                         : wt_session_accept_uni(s, cq, user, NULL);
    OK(status);
}

/* Does what a stream's first bytes ask for. */
static int obeyed(const task *t, const wt_buf *buf) {
    char word[64] = {0};
    unsigned code;
    int at = 0;
    size_t len;
    const uint8_t *data = wt_buf_item(buf, 0, &len);
    if (t->seen) {
        return 0;
    }
    /* More may have arrived with it. */
    memcpy(word, data, len < sizeof word ? len : sizeof word - 1);
    if (sscanf(word, "reset %u", &code) == 1) {
        OK(wt_stream_reset(t->out, code));
    } else if (sscanf(word, "stop %u", &code) == 1) {
        OK(wt_stream_stop_sending(t->in, code));
    } else if (sscanf(word, "close %u %n", &code, &at) == 1) {
        OK(wt_session_close(t->session, code, (const uint8_t *)word + at, strlen(word + at)));
    } else {
        return 0;
    }
    return 1;
}

static void let_go(const task *t) {
    if (t->out != t->in) {
        OK(wt_stream_release(t->out));
    }
    OK(wt_stream_release(t->in));
}

/* Goes on after an operation of a session that worked. */
static void answer(pair *p, const task *t, const wt_completion *one) {
    static wt_bytes items[WT_DATAGRAM_BATCH_MAX];
    wt_session s = t->session;
    switch (t->what) {
    case CLOSED: {
        wt_str why = {0};
        why.data = wt_buf_item(one->buf, 0, &why.len);
        printf("closed %u %.*s\n", one->error.session_code, (int)why.len, (const char *)why.data);
        fflush(stdout);
        OK(wt_session_release(s));
        break;
    }
    case DATAGRAMS: {
        size_t count = wt_buf_count(one->buf);
        for (size_t i = 0; i < count; i++) {
            items[i].data = wt_buf_item(one->buf, i, &items[i].len);
        }
        OK(wt_session_send_datagrams(s, p->cq, items, count, about(IGNORE, 0, 0, 0, 0), NULL));
        listen_again(p->cq, s, DATAGRAMS);
        break;
    }
    case BIDI:
        OK(wt_stream_read(one->handle, p->cq, PIECE, about(READ, s, one->handle, one->handle, 0),
                          NULL));
        listen_again(p->cq, s, BIDI);
        break;
    case UNI:
        OK(wt_session_open_uni(s, p->cq, 0, about(OPEN, s, one->handle, 0, 0), NULL));
        listen_again(p->cq, s, UNI);
        break;
    case OPEN:
        OK(wt_stream_read(t->in, p->cq, PIECE, about(READ, s, t->in, one->handle, 0), NULL));
        break;
    case READ: {
        if (one->kind == WT_RESULT_END) {
            OK(wt_stream_finish(t->out, p->cq, about(FINISH, s, t->in, t->out, 1), NULL));
            break;
        }
        if (obeyed(t, one->buf)) {
            let_go(t);
            break;
        }
        static uint8_t copy[PIECE];
        OK(wt_buf_copy(one->buf, copy, sizeof copy));
        OK(wt_stream_write(t->out, p->cq, copy, wt_buf_size(one->buf),
                           about(WRITE, s, t->in, t->out, 1), NULL));
        break;
    }
    case WRITE:
        OK(wt_stream_read(t->in, p->cq, PIECE, about(READ, s, t->in, t->out, 1), NULL));
        break;
    case FINISH:
        let_go(t);
        break;
    default:
        break;
    }
}

static void welcome(pair *p, wt_request request) {
    wt_request_details details;
    OK(wt_request_info(request, &details, sizeof details));
    int no = details.path.len == 3 && memcmp(details.path.data, "/no", 3) == 0;
    int end = details.path.len == 4 && memcmp(details.path.data, "/end", 4) == 0;
    if (no || end) {
        OK(wt_request_reject(request, WT_REJECT_FORBIDDEN));
    } else {
        OK(wt_request_accept(request, p->cq, about(ADMIT, 0, 0, 0, 0), NULL));
    }
    OK(wt_request_release(request));
    if (end) {
        OK(wt_engine_shutdown(p->engine, p->cq, LIMIT_MS, about(STOP, 0, 0, 0, 0), NULL));
    } else {
        OK(wt_server_accept(p->server, p->cq, about(REQUEST, 0, 0, 0, 0), NULL));
    }
}

static void serve(const char *cert, const char *key) {
    pair p;
    wt_server_config config;
    setup(&p);
    wt_server_config_init(&config);
    config.host = str("127.0.0.1");
    config.cert_pem.data = file(cert, &config.cert_pem.len);
    config.key_pem.data = file(key, &config.key_pem.len);
    p.server = listen_on(&p, &config);
    OK(wt_server_accept(p.server, p.cq, about(REQUEST, 0, 0, 0, 0), NULL));
    printf("port %u\n", wt_server_port(p.server));
    fflush(stdout);
    for (int going = 1; going;) {
        wt_completion one;
        CHECK(wt_cq_wait(p.cq, &one, sizeof one, 1, 6 * LIMIT_MS) == 1);
        task *t = (task *)(uintptr_t)one.user_data;
        int over = one.error.code != WT_OK || (one.kind == WT_RESULT_END && t->what != READ);
        if (t->what == STOP) {
            OK(one.error.code);
            going = 0;
        } else if (over) {
            /* A stream or its session ended first. */
            if (one.kind == WT_RESULT_HANDLE) {
                wt_stream_release(one.handle);
            }
            if (t->in != 0) {
                let_go(t);
            }
        } else if (t->what == REQUEST) {
            welcome(&p, one.handle);
        } else if (t->what == ADMIT) {
            OK(wt_session_closed(one.handle, p.cq, about(CLOSED, one.handle, 0, 0, 0), NULL));
            listen_again(p.cq, one.handle, DATAGRAMS);
            listen_again(p.cq, one.handle, BIDI);
            listen_again(p.cq, one.handle, UNI);
        } else {
            answer(&p, t, &one);
        }
        wt_buf_release(one.buf);
        free(t);
    }
    OK(wt_server_release(p.server));
    OK(wt_cq_release(p.cq));
    OK(wt_engine_release(p.engine));
}

static wt_session reach(pair *p, const char *url, const uint8_t *hash) {
    wt_client_config config;
    wt_client_trust trust;
    wt_client_config_init(&config);
    wt_client_trust_init(&trust);
    trust.trust = WT_TRUST_PINNED;
    trust.certificate_hashes = hash;
    trust.certificate_hash_count = 1;
    config.trust = &trust;
    OK(wt_client_connect(p->engine, p->cq, (const uint8_t *)url, strlen(url), &config, 1, NULL,
                         NULL));
    return done_with(p->cq, 1, WT_OK, WT_RESULT_HANDLE).handle;
}

static wt_stream open_bidi(pair *p) {
    OK(wt_session_open_bidi(p->client, p->cq, LIMIT_MS, 2, NULL));
    return done_with(p->cq, 2, WT_OK, WT_RESULT_HANDLE).handle;
}

static void say(pair *p, wt_stream stream, const char *what) {
    OK(wt_stream_write(stream, p->cq, (const uint8_t *)what, strlen(what), 3, NULL));
    done_with(p->cq, 3, WT_OK, WT_RESULT_NONE);
}

static void datagrams(pair *p) {
    static const char *const words[] = {"one", "", "three"};
    wt_bytes items[3];
    int back[3] = {0};
    for (size_t i = 0; i < 3; i++) {
        items[i] = str(words[i]);
    }
    OK(wt_session_send_datagrams(p->client, p->cq, items, 3, 4, NULL));
    done_with(p->cq, 4, WT_OK, WT_RESULT_NONE);
    for (size_t got = 0; got < 3;) {
        OK(wt_session_read_datagrams(p->client, p->cq, 3, 5, NULL));
        wt_buf *buf = done_with(p->cq, 5, WT_OK, WT_RESULT_BUFFER).buf;
        for (size_t i = 0; i < wt_buf_count(buf); i++, got++) {
            for (size_t w = 0; w < 3; w++) {
                back[w] += same(buf, i, words[w]);
            }
        }
        wt_buf_release(buf);
    }
    CHECK(back[0] == 1 && back[1] == 1 && back[2] == 1);
}

/* Sends and receives at once, as neither side buffers all of it. */
static void bulk(pair *p) {
    static uint8_t piece[PIECE];
    size_t sent = PIECE;
    size_t got = 0;
    int finished = 0;
    wt_stream stream = open_bidi(p);
    for (size_t i = 0; i < PIECE; i++) {
        piece[i] = (uint8_t)(i * 31 % 251);
    }
    OK(wt_stream_write(stream, p->cq, piece, PIECE, 3, NULL));
    OK(wt_stream_read(stream, p->cq, PIECE, 6, NULL));
    for (int ended = 0; !ended || !finished;) {
        wt_completion one = next(p->cq);
        OK(one.error.code);
        if (one.user_data == 3 && sent < BULK) {
            OK(wt_stream_write(stream, p->cq, piece, PIECE, 3, NULL));
            sent += PIECE;
        } else if (one.user_data == 3) {
            OK(wt_stream_finish(stream, p->cq, 7, NULL));
        } else if (one.user_data == 7) {
            finished = 1;
        } else if (one.kind == WT_RESULT_END) {
            ended = 1;
        } else {
            static uint8_t back[PIECE];
            OK(wt_buf_copy(one.buf, back, sizeof back));
            for (size_t i = 0; i < wt_buf_size(one.buf); i++, got++) {
                CHECK(back[i] == piece[got % PIECE]);
            }
            wt_buf_release(one.buf);
            OK(wt_stream_read(stream, p->cq, PIECE, 6, NULL));
        }
    }
    CHECK(got == BULK);
    OK(wt_stream_release(stream));
}

static void one_way(pair *p) {
    char back[16] = {0};
    size_t got = 0;
    OK(wt_session_open_uni(p->client, p->cq, LIMIT_MS, 2, NULL));
    wt_stream out = done_with(p->cq, 2, WT_OK, WT_RESULT_HANDLE).handle;
    say(p, out, "one way");
    OK(wt_stream_finish(out, p->cq, 7, NULL));
    done_with(p->cq, 7, WT_OK, WT_RESULT_NONE);
    OK(wt_session_accept_uni(p->client, p->cq, 8, NULL));
    wt_stream in = done_with(p->cq, 8, WT_OK, WT_RESULT_HANDLE).handle;
    for (;;) {
        OK(wt_stream_read(in, p->cq, sizeof back, 6, NULL));
        wt_completion one = next(p->cq);
        OK(one.error.code);
        if (one.kind == WT_RESULT_END) {
            break;
        }
        CHECK(got + wt_buf_size(one.buf) < sizeof back);
        OK(wt_buf_copy(one.buf, (uint8_t *)back + got, sizeof back - got));
        got += wt_buf_size(one.buf);
        wt_buf_release(one.buf);
    }
    CHECK(strcmp(back, "one way") == 0);
    OK(wt_stream_release(in));
    OK(wt_stream_release(out));
}

static void refusals(pair *p) {
    wt_stream stream = open_bidi(p);
    say(p, stream, "reset 77");
    OK(wt_stream_read(stream, p->cq, PIECE, 6, NULL));
    wt_error error = done_with(p->cq, 6, WT_E_STREAM_RESET, WT_RESULT_NONE).error;
    CHECK(error.flags & WT_ERROR_HAS_STREAM_CODE && error.stream_code == 77);
    OK(wt_stream_release(stream));

    stream = open_bidi(p);
    say(p, stream, "stop 78");
    /* The peer's answer takes a moment to arrive. */
    for (;;) {
        OK(wt_stream_write(stream, p->cq, TEXT("more"), 3, NULL));
        wt_completion one = next(p->cq);
        if (one.error.code != WT_OK) {
            EXPECT(one.error.code, WT_E_STOP_SENDING);
            CHECK(one.error.stream_code == 78);
            break;
        }
    }
    OK(wt_stream_release(stream));
}

static void ask(const char *url, const char *hex) {
    pair p;
    uint8_t hash[32];
    for (size_t i = 0; i < sizeof hash; i++) {
        unsigned byte;
        CHECK(sscanf(hex + 2 * i, "%2x", &byte) == 1);
        hash[i] = (uint8_t)byte;
    }
    setup(&p);
    p.client = reach(&p, url, hash);
    datagrams(&p);
    bulk(&p);
    one_way(&p);
    refusals(&p);

    OK(wt_session_closed(p.client, p.cq, 9, NULL));
    OK(wt_session_open_uni(p.client, p.cq, LIMIT_MS, 2, NULL));
    wt_stream stream = done_with(p.cq, 2, WT_OK, WT_RESULT_HANDLE).handle;
    OK(wt_stream_write(stream, p.cq, TEXT("close 42 enough"), IGNORE, NULL));
    wt_completion over = next(p.cq);
    if (over.user_data == IGNORE) {
        over = next(p.cq);
    }
    CHECK(over.user_data == 9 && over.kind == WT_RESULT_CLOSED);
    CHECK(over.error.session_code == 42 && same(over.buf, 0, "enough"));
    wt_buf_release(over.buf);
    OK(wt_stream_release(stream));
    OK(wt_session_release(p.client));

    p.client = reach(&p, url, hash);
    OK(wt_session_close(p.client, 43, TEXT("bye")));
    p.peer = 0;
    p.server = 0;
    teardown(&p);
}

int main(int argc, char **argv) {
    if (argc == 4 && strcmp(argv[1], "serve") == 0) {
        serve(argv[2], argv[3]);
    } else if (argc == 4 && strcmp(argv[1], "connect") == 0) {
        ask(argv[2], argv[3]);
    } else {
        return 2;
    }
    return 0;
}
