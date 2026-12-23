/* One queue and one session used by many threads at once. */
#include "harness.h"

#include <pthread.h>
#include <stdatomic.h>

enum { SENDERS = 4, WAITERS = 3, EACH = 500 };

typedef struct {
    pair p;
    wt_cq cq;
    atomic_int submitted;
    atomic_int completed;
    atomic_int cancelled;
} shared;

/* Submits operations that finish by themselves and ones only a cancel ends. */
static void *submit_many(void *argument) {
    shared *s = argument;
    const wt_bytes item = str("x");
    for (int i = 0; i < EACH; i++) {
        wt_op op;
        wt_status status = i % 2 ? wt_session_send_datagrams(s->p.client, s->cq, &item, 1, 1, &op)
                                 : wt_session_closed(s->p.peer, s->cq, 2, &op);
        if (status == WT_E_QUEUE_FULL) {
            i--;
            sched_yield();
            continue;
        }
        OK(status);
        atomic_fetch_add(&s->submitted, 1);
        OK(wt_op_cancel(s->cq, op));
    }
    return NULL;
}

static void *collect_many(void *argument) {
    shared *s = argument;
    wt_completion some[8];
    int32_t count;
    while ((count = wt_cq_wait(s->cq, some, sizeof *some, 8, -1)) > 0) {
        for (int32_t i = 0; i < count; i++) {
            if (some[i].error.code == WT_E_CANCELLED) {
                atomic_fetch_add(&s->cancelled, 1);
            } else {
                CHECK(some[i].user_data == 1);
                OK(some[i].error.code);
            }
        }
        atomic_fetch_add(&s->completed, count);
    }
    CHECK(count == -WT_E_QUEUE_CLOSED);
    return NULL;
}

static void every_operation_completes_once(void) {
    shared s = {0};
    pthread_t senders[SENDERS];
    pthread_t waiters[WAITERS];
    establish(&s.p);
    OK(wt_cq_new(s.p.engine, 16, NULL, NULL, &s.cq));
    for (int i = 0; i < WAITERS; i++) {
        CHECK(pthread_create(&waiters[i], NULL, collect_many, &s) == 0);
    }
    for (int i = 0; i < SENDERS; i++) {
        CHECK(pthread_create(&senders[i], NULL, submit_many, &s) == 0);
    }
    for (int i = 0; i < SENDERS; i++) {
        pthread_join(senders[i], NULL);
    }
    OK(wt_cq_close(s.cq));
    for (int i = 0; i < WAITERS; i++) {
        pthread_join(waiters[i], NULL);
    }
    CHECK(s.submitted == SENDERS * EACH && s.completed == SENDERS * EACH);
    CHECK(s.cancelled >= SENDERS * EACH / 2);
    OK(wt_cq_release(s.cq));
    teardown(&s.p);
}

static void *release_session(void *argument) {
    return (void *)(intptr_t)wt_session_release(*(wt_session *)argument);
}

/* Two releases race: exactly one of them finds the handle. */
static void one_release_wins(void) {
    for (int round = 0; round < 20; round++) {
        pair p;
        pthread_t threads[2];
        void *results[2];
        establish(&p);
        for (int i = 0; i < 2; i++) {
            CHECK(pthread_create(&threads[i], NULL, release_session, &p.client) == 0);
        }
        for (int i = 0; i < 2; i++) {
            pthread_join(threads[i], &results[i]);
        }
        intptr_t sum = (intptr_t)results[0] + (intptr_t)results[1];
        CHECK(sum == WT_E_INVALID_HANDLE);
        p.client = 0;
        teardown(&p);
    }
}

void test_threads(void) {
    every_operation_completes_once();
    one_release_wins();
}
