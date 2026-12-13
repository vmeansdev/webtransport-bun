// Linux-only loopback check for the compiled example. No pinned objects.
// Send on one fixed four-tuple so ordinary reuseport hashing cannot pass.
#include <arpa/inet.h>
#include <bpf/bpf.h>
#include <bpf/libbpf.h>
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { \
    fprintf(stderr, "line %d: %s failed (errno %d)\n", __LINE__, #expr, errno); \
    exit(EXIT_FAILURE); \
} } while (0)

struct fixture {
    struct sockaddr_in address;
    struct pollfd receivers[64];
    int sender, stats;
    unsigned slots, sequence, fallbacks;
    uint64_t visited;
};

// Different arithmetic from the filter: widen and reduce each product.
static uint32_t reference(const uint8_t *prefix)
{
    uint64_t value = 2166136261;
    for (unsigned i = 0; i < 8; ++i)
        value = ((value ^ prefix[i]) * 16777619) % (1ULL << 32);
    return value;
}

static uint64_t counter(int fd, uint32_t key)
{
    int cpus = libbpf_num_possible_cpus();
    CHECK(cpus > 0);
    uint64_t *values = calloc(cpus, sizeof(*values)), sum = 0;
    CHECK(values && bpf_map_lookup_elem(fd, &key, values) == 0);
    for (int i = 0; i < cpus; ++i)
        sum += values[i];
    free(values);
    return sum;
}

static void probe(struct fixture *f, int expected, uint8_t kind,
                  const uint8_t *cid, uint8_t length)
{
    // QUIC v1 header fixture. Only the routing prefix is interpreted.
    uint8_t sent[1200] = {kind, 0, 0, 0, 1, length}, received[1201];
    memcpy(sent + 6, cid, length);
    uint32_t marker = htonl(++f->sequence);
    memcpy(sent + sizeof(sent) - sizeof(marker), &marker, sizeof(marker));
    CHECK(send(f->sender, sent, sizeof(sent), 0) == (ssize_t)sizeof(sent));
    CHECK(poll(f->receivers, f->slots, 2000) == 1);
    unsigned actual = 0;
    while (actual < f->slots && !(f->receivers[actual].revents & POLLIN))
        ++actual;
    CHECK(actual < f->slots);
    CHECK(recv(f->receivers[actual].fd, received, sizeof(received), MSG_DONTWAIT)
          == (ssize_t)sizeof(sent));
    CHECK(memcmp(sent, received, sizeof(sent)) == 0);
    if (expected < 0) {
        ++f->fallbacks;
    } else {
        if (actual != (unsigned)expected) {
            fprintf(stderr, "packet %u length %u expected socket %d received %u\n",
                    f->sequence, length, expected, actual);
            exit(EXIT_FAILURE);
        }
        f->visited |= 1ULL << actual;
    }
    // Even a coincidental kernel hash hit must not count as steering.
    CHECK(counter(f->stats, 0) == f->sequence - f->fallbacks);
    CHECK(counter(f->stats, 1) == f->fallbacks);
}

static void exercise(struct fixture *f)
{
    static const struct {
        uint8_t prefix[8];
        uint32_t hash;
    } known[] = {
        {{0}, 0x9be17165},
        {{255,255,255,255,255,255,255,255}, 0x6cae0a5d},
        {{1,2,3,4,5,6,7,8}, 0x2804678d},
        {{0xde,0xad,0xbe,0xef,0,0x11,0x22,0x33}, 0xfd6feed7},
        {{0x12,0x34,0x56,0x78,0x9a,0xbc,0xde,0xf0}, 0x7a05bbb5},
    };
    uint8_t cid[20] = {0};
    for (unsigned i = 0; i < sizeof(known) / sizeof(*known); ++i) {
        memcpy(cid, known[i].prefix, 8);
        CHECK(reference(cid) == known[i].hash);
        int slot = known[i].hash % f->slots;
        probe(f, slot, 0xc0, cid, 8);
        memset(cid + 8, 0xa5, 12);
        probe(f, slot, 0xc0, cid, 20);
        probe(f, slot, 0xc0, cid, 20); // retransmitted Initial with the same DCID
        memset(cid + 8, 0x5a, 12);
        probe(f, slot, 0xc0, cid, 20);
        probe(f, slot, 0xd0, cid, 20);
    }
    // Position-sensitive one-byte perturbations and a deterministic corpus.
    memset(cid, 0, sizeof(cid));
    for (int pos = 0; pos < 8; ++pos) {
        for (int bit = 0; bit < 8; ++bit) {
            cid[pos] = 1u << bit;
            probe(f, reference(cid) % f->slots, 0xc0, cid, 20);
        }
        cid[pos] = 0;
    }
    uint32_t state = 0x12345678;
    for (int i = 0; i < 512; ++i) {
        for (unsigned j = 0; j < sizeof(cid); ++j) {
            state = state * 1664525u + 1013904223u;
            cid[j] = state >> 24;
        }
        probe(f, reference(cid) % f->slots, 0xc0, cid, 20);
    }
    CHECK(f->visited == (UINT64_MAX >> (64 - f->slots)));
    probe(f, -1, 0xc0, cid, 7);
    memset(cid, 0, sizeof(cid));
    cid[2] = 1;
    probe(f, 0, 0xc0, cid, 11); // server ID 1, assigned slot 0
    cid[2] = f->slots;
    probe(f, f->slots - 1, 0xc0, cid, 11); // highest server ID, not slot zero
    cid[2] = 0;
    probe(f, -1, 0xc0, cid, 11); // missing server ID
}

int main(int argc, char **argv)
{
    CHECK(argc == 3);
    struct bpf_object *obj = bpf_object__open_file(argv[1], NULL);
    CHECK(obj && !libbpf_get_error(obj));
    CHECK(bpf_object__load(obj) == 0);
    struct bpf_program *program = bpf_object__find_program_by_name(obj, "steer_by_cid");
    struct bpf_map *socks = bpf_object__find_map_by_name(obj, "socks");
    CHECK(program && socks);
    int program_fd = bpf_program__fd(program);
    int ids = bpf_object__find_map_fd_by_name(obj, "slot_by_server_id");
    struct fixture f = {
        .slots = bpf_map__max_entries(socks),
        .stats = bpf_object__find_map_fd_by_name(obj, "steer_stats"),
        .address = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)},
    };
    CHECK((f.slots == 4 && strcmp(argv[2], "4") == 0) ||
          (f.slots == 24 && strcmp(argv[2], "24") == 0));
    CHECK(program_fd >= 0 && ids >= 0 && f.stats >= 0);
    socklen_t len = sizeof(f.address);
    for (uint32_t slot = 0; slot < f.slots; ++slot) {
        int fd = socket(AF_INET, SOCK_DGRAM, 0), one = 1;
        CHECK(fd >= 0);
        f.receivers[slot] = (struct pollfd){.fd = fd, .events = POLLIN};
        CHECK(setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &one, sizeof(one)) == 0);
        CHECK(bind(fd, (struct sockaddr *)&f.address, len) == 0);
        CHECK(getsockname(fd, (struct sockaddr *)&f.address, &len) == 0);
        uint64_t socket_value = fd;
        CHECK(bpf_map_update_elem(bpf_map__fd(socks), &slot, &socket_value, BPF_ANY) == 0);
        uint8_t key[8] = {0, slot + 1};
        CHECK(bpf_map_update_elem(ids, key, &slot, BPF_ANY) == 0);
    }
    CHECK(setsockopt(f.receivers[0].fd, SOL_SOCKET, SO_ATTACH_REUSEPORT_EBPF,
                     &program_fd, sizeof(program_fd)) == 0);
    f.sender = socket(AF_INET, SOCK_DGRAM, 0);
    CHECK(f.sender >= 0);
    CHECK(connect(f.sender, (struct sockaddr *)&f.address, len) == 0);
    exercise(&f);
    // Five fixed prefixes with five probes each, 64 bit flips, 512
    // generated IDs and four length/server-ID boundary probes.
    CHECK(f.sequence == 605);
    CHECK(f.fallbacks == 2);
    printf("%s: %u UDP sockets, %u packets, %u steered, %u fallbacks\n",
           argv[1], f.slots, f.sequence, f.sequence - f.fallbacks, f.fallbacks);
    close(f.sender);
    for (unsigned i = 0; i < f.slots; ++i)
        close(f.receivers[i].fd);
    bpf_object__close(obj);
    return 0;
}
