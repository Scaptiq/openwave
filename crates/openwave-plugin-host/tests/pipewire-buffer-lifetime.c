/* Exercise the production callback with real PipeWire types and a deterministic
 * buffer owner. No server, audio devices or third-party plugin is required. */
#include <assert.h>
#include <pipewire/pipewire.h>
#include <pipewire/filter.h>

struct test_port {
    struct pw_buffer buffer;
    struct spa_buffer spa;
    struct spa_data data;
    struct spa_chunk chunk;
    float samples[16];
    unsigned acquired, returned;
    int available, input;
};
static struct test_port ports[4];
static unsigned calls, quits;
static int processor_error;

static struct pw_buffer *test_dequeue(void *opaque) {
    struct test_port *port = opaque;
    if (!port->available) return NULL;
    assert(!port->acquired && !port->returned);
    port->acquired++;
    return &port->buffer;
}
static int test_queue(void *opaque, struct pw_buffer *buffer) {
    struct test_port *port = opaque;
    assert(buffer == &port->buffer && port->acquired == 1 && !port->returned);
    port->returned++;
    /* Upstream can overwrite a returned input immediately. */
    if (port->input)
        for (unsigned i = 0; i < 16; i++) port->samples[i] = -99.0f;
    return 0;
}
static int test_quit(struct pw_main_loop *loop) {
    (void)loop;
    quits++;
    return 0;
}

#define pw_filter_dequeue_buffer test_dequeue
#define pw_filter_queue_buffer test_queue
#define pw_main_loop_quit test_quit
#include "../src/pipewire-filter.c"
#undef pw_filter_dequeue_buffer
#undef pw_filter_queue_buffer
#undef pw_main_loop_quit

static int effect(void *opaque, unsigned frames,
        const float *const *inputs, float *const *outputs) {
    (void)opaque;
    calls++;
    for (unsigned p = 0; p < 4; p++) assert(!ports[p].returned);
    for (unsigned ch = 0; ch < 2; ch++) {
        assert(ports[ch + 2].acquired == 1);
        for (unsigned i = 0; i < frames; i++)
            outputs[ch][i] = inputs[ch] ? inputs[ch][i] * 0.25f : 0.0f;
    }
    return processor_error;
}
static struct worker setup(void) {
    calls = quits = 0;
    processor_error = 0;
    memset(ports, 0, sizeof(ports));
    for (unsigned p = 0; p < 4; p++) {
        struct test_port *port = &ports[p];
        port->available = 1;
        port->input = p < 2;
        port->buffer.buffer = &port->spa;
        port->spa.n_datas = 1;
        port->spa.datas = &port->data;
        port->data.data = port->samples;
        port->data.maxsize = sizeof(port->samples);
        port->data.chunk = &port->chunk;
        port->chunk.size = 8 * sizeof(float);
        for (unsigned i = 0; i < 16; i++) port->samples[i] = (float)(p + 1);
    }
    return (struct worker){.inputs = {&ports[0], &ports[1]},
        .outputs = {&ports[2], &ports[3]}, .channels = 2, .rate = 48000,
        .capacity = 8, .process = effect};
}
static void check_returns(void) {
    for (unsigned p = 0; p < 4; p++)
        assert(ports[p].acquired == ports[p].returned);
}
static void *check_signal_mask(void *unused) {
    (void)unused;
    sigset_t current;
    assert(pthread_sigmask(SIG_BLOCK, NULL, &current) == 0);
    assert(sigismember(&current, SIGINT) == 1);
    assert(sigismember(&current, SIGTERM) == 1);
    return NULL;
}
int main(void) {
    assert(openwave_plugin_prepare_signals() == 0);
    pthread_t child;
    assert(pthread_create(&child, NULL, check_signal_mask, NULL) == 0);
    assert(pthread_join(child, NULL) == 0);
    struct spa_io_position position = {0};
    position.clock.duration = 8;
    position.clock.rate.num = 1;
    position.clock.rate.denom = 48000;
    struct worker worker = setup();
    process(&worker, &position);
    assert(calls == 1 && quits == 0 && worker.status == 0);
    check_returns();
    for (unsigned i = 0; i < 8; i++) {
        assert(ports[2].samples[i] == 0.25f);
        assert(ports[3].samples[i] == 0.5f);
    }
    assert(ports[2].samples[8] == 3.0f && ports[3].samples[8] == 4.0f);

    worker = setup();
    ports[0].chunk.flags = SPA_CHUNK_FLAG_EMPTY;
    process(&worker, &position);
    assert(calls == 1 && ports[2].samples[0] == 0.0f && ports[3].samples[0] == 0.5f);
    check_returns();

    worker = setup();
    ports[0].available = 0;
    process(&worker, &position);
    assert(calls == 1 && quits == 0 && ports[2].samples[0] == 0.0f);
    assert(ports[3].samples[0] == 0.5f);
    check_returns();

    worker = setup();
    processor_error = 1;
    process(&worker, &position);
    assert(calls == 1 && quits == 1 && worker.status == 2);
    for (unsigned p = 2; p < 4; p++)
        for (unsigned i = 0; i < 8; i++) assert(ports[p].samples[i] == 0.0f);
    check_returns();

    worker = setup();
    ports[3].available = 0;
    process(&worker, &position);
    assert(calls == 0 && quits == 0);
    assert(worker.pending_outputs[0] == &ports[2].buffer);
    assert(ports[2].acquired == 1 && ports[2].returned == 0);
    assert(ports[0].returned == 1 && ports[1].returned == 1);
    // The other output becomes available on the following callback. Keep the
    // first output owned, and supply fresh input buffers for that graph cycle.
    for (unsigned p = 0; p < 2; p++) {
        ports[p].acquired = ports[p].returned = 0;
        for (unsigned i = 0; i < 16; i++) ports[p].samples[i] = (float)(p + 1);
    }
    ports[3].available = 1;
    process(&worker, &position);
    assert(calls == 1 && quits == 0);
    assert(ports[2].samples[0] == 0.25f && ports[3].samples[0] == 0.5f);
    assert(!worker.pending_outputs[0] && !worker.pending_outputs[1]);
    check_returns();

    worker = setup();
    ports[3].available = 0;
    process(&worker, &position);
    remove_buffer(&worker, &ports[2], &ports[2].buffer);
    assert(!worker.pending_outputs[0]);

    worker = setup();
    ports[2].available = 0;
    process(&worker, &position);
    assert(worker.pending_outputs[1] == &ports[3].buffer);
    // Fail on the first input before visiting the retained second output.
    // The failure path still has to return that output without stale audio.
    ports[0].acquired = ports[0].returned = 0;
    ports[0].data.maxsize = sizeof(float);
    process(&worker, &position);
    assert(quits == 1 && worker.status == 3 && calls == 0);
    assert(ports[3].returned == 1 && ports[3].chunk.size == 0);
    assert(!worker.pending_outputs[1]);
    check_returns();

    worker = setup();
    ports[2].data.maxsize = sizeof(float);
    process(&worker, &position);
    assert(calls == 0 && quits == 1 && worker.status == 3);
    assert(ports[2].chunk.size == 0 && ports[2].samples[0] == 3.0f);
    check_returns();

    worker = setup();
    position.clock.duration = 9;
    process(&worker, &position);
    assert(calls == 0 && quits == 1 && worker.status == 3);
    for (unsigned p = 0; p < 4; p++) assert(!ports[p].acquired);

    worker = setup();
    state_changed(&worker, PW_FILTER_STATE_UNCONNECTED, PW_FILTER_STATE_UNCONNECTED, NULL);
    state_changed(&worker, PW_FILTER_STATE_CONNECTING, PW_FILTER_STATE_PAUSED, NULL);
    state_changed(&worker, PW_FILTER_STATE_PAUSED, PW_FILTER_STATE_STREAMING, NULL);
    assert(quits == 0 && worker.status == 0);
    state_changed(&worker, PW_FILTER_STATE_STREAMING, PW_FILTER_STATE_UNCONNECTED, "server lost");
    assert(quits == 1 && worker.status == 5);

    worker = setup();
    quit(&worker, SIGTERM);
    assert(quits == 1 && worker.stopping);
    state_changed(&worker, PW_FILTER_STATE_STREAMING, PW_FILTER_STATE_UNCONNECTED, NULL);
    assert(quits == 1 && worker.status == 0);
    puts("PipeWire buffer lifetime, failure paths and disconnect lifecycle passed");
    return 0;
}
