// Does a thread waiting to read a Unix socket wake when the socket is shut down?
//
// Each round makes a pair of connected sockets, puts a thread on each to read until its
// end, ends one of them, and gives both threads a second to notice. `probe` builds and runs this.

#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

enum { NOTICE_WITHIN_MS = 1000 };

struct reader {
    int socket;
    bool polls_first;
    atomic_bool ended;
};

static void sleep_ms(long ms) {
    struct timespec length = {ms / 1000, (ms % 1000) * 1000000};
    nanosleep(&length, NULL);
}

static void fail(const char *what) {
    perror(what);
    exit(1);
}

static void *read_until_the_end(void *argument) {
    struct reader *reader = argument;
    char bytes[64];
    for (;;) {
        if (reader->polls_first) {
            struct pollfd readable = {.fd = reader->socket, .events = POLLIN};
            poll(&readable, 1, -1);
        }
        ssize_t count = recv(reader->socket, bytes, sizeof bytes, 0);
        if (count > 0 || (count < 0 && errno == EINTR)) continue;
        break;
    }
    atomic_store(&reader->ended, true);
    return NULL;
}

static struct reader *start_reader(int socket, bool polls_first) {
    // Never freed: a reader that sleeps on still uses it.
    struct reader *reader = calloc(1, sizeof *reader);
    if (reader == NULL) fail("calloc");
    reader->socket = socket;
    reader->polls_first = polls_first;
    pthread_t thread;
    if (pthread_create(&thread, NULL, read_until_the_end, reader) != 0) fail("pthread_create");
    pthread_detach(thread);
    return reader;
}

static bool ends_in_time(struct reader *reader) {
    for (int waited_ms = 0; waited_ms < NOTICE_WITHIN_MS; waited_ms++) {
        if (atomic_load(&reader->ended)) return true;
        sleep_ms(1);
    }
    return atomic_load(&reader->ended);
}

int main(int count, char **arguments) {
    if (count != 5) {
        fprintf(stderr, "usage: %s <rounds> recv|poll shutdown|close <pause-ms>\n", arguments[0]);
        return 2;
    }
    int rounds = atoi(arguments[1]);
    bool polls_first = strcmp(arguments[2], "poll") == 0;
    bool closes = strcmp(arguments[3], "close") == 0;
    long pause_ms = atol(arguments[4]);

    int near_lost = 0, far_lost = 0, lost_count = 0;
    struct reader **lost = calloc(2 * (size_t)rounds, sizeof *lost);
    if (lost == NULL) fail("calloc");

    for (int round = 0; round < rounds; round++) {
        int pair[2];
        if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair) != 0) fail("socketpair");
        int near = pair[0], far = pair[1];

        // Closing a socket that a thread is reading is a mistake of its own, so then only the
        // other end has a reader.
        struct reader *near_reader = closes ? NULL : start_reader(near, polls_first);
        struct reader *far_reader = start_reader(far, polls_first);
        if (pause_ms > 0) sleep_ms(pause_ms);

        if (closes) {
            if (close(near) != 0) fail("close");
        } else if (shutdown(near, SHUT_RDWR) != 0) {
            fail("shutdown");
        }

        bool near_ended = near_reader == NULL || ends_in_time(near_reader);
        bool far_ended = ends_in_time(far_reader);
        if (!near_ended) {
            near_lost++;
            lost[lost_count++] = near_reader;
        }
        if (!far_ended) {
            far_lost++;
            lost[lost_count++] = far_reader;
        }
        // A lost reader's sockets stay open, so that nothing else can wake it.
        if (near_ended && far_ended) {
            if (!closes) close(near);
            close(far);
        }
    }

    int asleep_at_the_end = 0;
    for (int index = 0; index < lost_count; index++)
        if (!atomic_load(&lost[index]->ended)) asleep_at_the_end++;

    char near_result[32] = "no reader", far_result[32];
    if (!closes) snprintf(near_result, sizeof near_result, "%d of %d", near_lost, rounds);
    snprintf(far_result, sizeof far_result, "%d of %d", far_lost, rounds);
    printf("%-6s %-10s %5ld ms   %-14s %-14s %d\n", arguments[2], arguments[3], pause_ms,
           near_result, far_result, asleep_at_the_end);
    return 0;
}
