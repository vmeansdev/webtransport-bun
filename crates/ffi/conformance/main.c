#include "harness.h"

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
        {"bounds", test_bounds},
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
