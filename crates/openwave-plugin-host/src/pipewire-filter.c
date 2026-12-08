/* Minimal PipeWire ABI boundary. All plugin processing stays in Rust.
 * No RT_PROCESS flag: callbacks and plugin lifetime share the worker main loop.
 * This is a separate process, not a hard-real-time performance guarantee. */
#include <pipewire/pipewire.h>
#include <pipewire/filter.h>
#include <spa/param/latency-utils.h>
#include <spa/param/buffers.h>
#include <spa/param/audio/format-utils.h>
#include <signal.h>
#include <pthread.h>
#include <inttypes.h>
#include <stdlib.h>
#include <stdio.h>
#include <string.h>

typedef int (*process_fn)(void *, unsigned, const float *const *, float *const *);
typedef int (*service_fn)(void *);

/* Call before loading plugins or creating PipeWire threads. signalfd handling
 * requires these signals blocked in every thread; threads inherit this mask. */
int openwave_plugin_prepare_signals(void) {
    sigset_t signals;
    sigemptyset(&signals);
    sigaddset(&signals, SIGINT);
    sigaddset(&signals, SIGTERM);
    return pthread_sigmask(SIG_BLOCK, &signals, NULL);
}

struct worker {
    struct pw_main_loop *loop;
    struct pw_filter *filter;
    void *inputs[2], *outputs[2], *userdata;
    struct pw_buffer *pending_outputs[2];
    unsigned channels, rate, capacity;
    int status;
    int stopping;
    int diagnostics;
    uint64_t cycles, frames_seen, missing_inputs, missing_outputs;
    uint64_t first_input_cycle, first_output_cycle;
    float input_peak, output_peak;
    process_fn process;
    service_fn service;
};

static void quit(void *opaque, int signal_number) {
    (void)signal_number;
    struct worker *worker = opaque;
    worker->stopping = 1;
    pw_main_loop_quit(worker->loop);
}

static void service(void *opaque, uint64_t expirations) {
    (void)expirations;
    struct worker *worker = opaque;
    if (!worker->stopping && !worker->status && worker->service(worker->userdata)) {
        worker->status = 6;
        pw_main_loop_quit(worker->loop);
    }
}

static void state_changed(void *opaque, enum pw_filter_state old,
        enum pw_filter_state state, const char *error) {
    struct worker *worker = opaque;
    if (worker->diagnostics)
        fprintf(stderr, "filter state %d -> %d: %s\n", old, state, error ? error : "");
    if (worker->stopping) return;
    if (state == PW_FILTER_STATE_ERROR) {
        worker->status = 4;
        pw_main_loop_quit(worker->loop);
    } else if (state == PW_FILTER_STATE_UNCONNECTED && old != PW_FILTER_STATE_UNCONNECTED) {
        /* Server loss and remote node removal are terminal for this instance.
         * The supervisor creates a new worker against the next graph. */
        worker->status = 5;
        pw_main_loop_quit(worker->loop);
    }
}

static void remove_buffer(void *opaque, void *port, struct pw_buffer *buffer) {
    struct worker *worker = opaque;
    for (unsigned channel = 0; channel < worker->channels; channel++)
        if (worker->outputs[channel] == port && worker->pending_outputs[channel] == buffer)
            worker->pending_outputs[channel] = NULL;
}

static void process(void *opaque, struct spa_io_position *position) {
    struct worker *worker = opaque;
    if (!position) return;
    unsigned frames = position->clock.duration;
    if (worker->diagnostics) {
        worker->cycles++;
        worker->frames_seen += frames;
    }
    const float *input[2] = {NULL, NULL};
    float *output[2] = {NULL, NULL};
    struct pw_buffer *in_buffers[2] = {NULL, NULL};
    /* Include every retained channel in cleanup even if validation fails before
     * the loop reaches that channel. */
    struct pw_buffer *out_buffers[2] = {
        worker->pending_outputs[0], worker->pending_outputs[1]
    };
    /* get_dsp_buffer() immediately requeues its buffer. That helper is suitable
     * for synchronous RT callbacks, but our main-loop callback runs alongside
     * PipeWire's data loop. Retain ownership until every read/write is done. */
    if (frames > worker->capacity || position->clock.rate.num != 1 ||
            position->clock.rate.denom != worker->rate) {
        worker->status = 3;
        pw_main_loop_quit(worker->loop);
        return;
    }
    if (!frames) return;
    for (unsigned channel = 0; channel < worker->channels; channel++) {
        in_buffers[channel] = pw_filter_dequeue_buffer(worker->inputs[channel]);
        out_buffers[channel] = worker->pending_outputs[channel];
        if (!out_buffers[channel])
            out_buffers[channel] = pw_filter_dequeue_buffer(worker->outputs[channel]);
        worker->pending_outputs[channel] = out_buffers[channel];
        if (in_buffers[channel]) {
            struct spa_buffer *buffer = in_buffers[channel]->buffer;
            if (buffer->n_datas != 1 || !buffer->datas[0].data ||
                    buffer->datas[0].maxsize < frames * sizeof(float)) goto invalid_buffer;
            struct spa_data *data = &buffer->datas[0];
            if (!data->chunk || data->chunk->offset != 0 ||
                    data->chunk->size > data->maxsize) goto invalid_buffer;
            if (data->chunk->size && !(data->chunk->flags & SPA_CHUNK_FLAG_EMPTY)) {
                if (data->chunk->size < frames * sizeof(float)) goto invalid_buffer;
                input[channel] = data->data;
            }
        }
        if (out_buffers[channel]) {
            struct spa_buffer *buffer = out_buffers[channel]->buffer;
            if (buffer->n_datas != 1 || !buffer->datas[0].data ||
                    !buffer->datas[0].chunk ||
                    buffer->datas[0].maxsize < frames * sizeof(float)) goto invalid_buffer;
            struct spa_data *data = &buffer->datas[0];
            data->chunk->offset = 0;
            data->chunk->size = frames * sizeof(float);
            data->chunk->stride = sizeof(float);
            data->chunk->flags = 0;
            output[channel] = data->data;
        }
    }
    if (worker->diagnostics) {
        for (unsigned channel = 0; channel < worker->channels; channel++) {
            if (!input[channel]) { worker->missing_inputs++; continue; }
            for (unsigned frame = 0; frame < frames; frame++) {
                float value = input[channel][frame];
                if (value < 0) value = -value;
                if (value > worker->input_peak) worker->input_peak = value;
                if (value > 0 && !worker->first_input_cycle)
                    worker->first_input_cycle = worker->cycles;
            }
        }
    }
    for (unsigned channel = 0; channel < worker->channels; channel++) {
        if (!output[channel]) {
            if (worker->diagnostics) worker->missing_outputs++;
            /* Async output ports can become writable on different cycles.
             * Retain the available channel until a complete stereo frame can
             * be published; recycling it now can keep both ports out of phase. */
            goto release_inputs;
        }
    }
    /* Input and output mappings can alias. Rust copies every input into its
     * private buffers before writing output; clearing here would erase input. */
    if (worker->process(worker->userdata, frames, input, output) != 0) {
        for (unsigned channel = 0; channel < worker->channels; channel++)
            memset(output[channel], 0, frames * sizeof(float));
        worker->status = 2;
        pw_main_loop_quit(worker->loop);
    }
    if (worker->diagnostics) {
        for (unsigned channel = 0; channel < worker->channels; channel++) {
            for (unsigned frame = 0; frame < frames; frame++) {
                float value = output[channel][frame];
                if (value < 0) value = -value;
                if (value > worker->output_peak) worker->output_peak = value;
                if (value > 0 && !worker->first_output_cycle)
                    worker->first_output_cycle = worker->cycles;
            }
        }
    }
    goto release_buffers;
invalid_buffer:
    worker->status = 3;
    pw_main_loop_quit(worker->loop);
    /* Do not publish a malformed output buffer's old contents. */
    for (unsigned channel = 0; channel < worker->channels; channel++) {
        if (out_buffers[channel] && out_buffers[channel]->buffer->n_datas == 1 &&
                out_buffers[channel]->buffer->datas[0].chunk)
            out_buffers[channel]->buffer->datas[0].chunk->size = 0;
    }
release_buffers:
    for (unsigned channel = 0; channel < worker->channels; channel++) {
        if (out_buffers[channel])
            pw_filter_queue_buffer(worker->outputs[channel], out_buffers[channel]);
        worker->pending_outputs[channel] = NULL;
    }
release_inputs:
    for (unsigned channel = 0; channel < worker->channels; channel++)
        if (in_buffers[channel])
            pw_filter_queue_buffer(worker->inputs[channel], in_buffers[channel]);
}

static const struct pw_filter_events events = {
    PW_VERSION_FILTER_EVENTS, .state_changed = state_changed, .process = process,
    .remove_buffer = remove_buffer
};

int openwave_plugin_filter(const char *name, const char *owner, const char *description,
        unsigned channels,
        unsigned rate, unsigned capacity, unsigned latency, unsigned publish_capture_source,
        process_fn callback, service_fn control, void *userdata) {
    if (!name || !owner || !description || !callback || channels < 1 || channels > 2 || !capacity ||
            capacity > INT32_MAX / sizeof(float)) return 1;
    struct worker worker = {.channels = channels, .rate = rate, .capacity = capacity,
        .process = callback, .service = control, .userdata = userdata, .status = 1};
    const char *diagnostics = getenv("OPENWAVE_PLUGIN_DIAGNOSTICS");
    worker.diagnostics = diagnostics && strcmp(diagnostics, "1") == 0;
    pw_init(NULL, NULL);
    worker.loop = pw_main_loop_new(NULL);
    if (!worker.loop) { pw_deinit(); return 1; }
    struct spa_source *service_timer = NULL;
    char node_rate[32];
    snprintf(node_rate, sizeof(node_rate), "1/%u", rate);
    const char *media_class = publish_capture_source ? "Audio/Source" : "Filter";
    const char *media_category = publish_capture_source ? "Capture" : "Filter";
    const char *media_role = publish_capture_source ? "Communication" : "DSP";
    worker.filter = pw_filter_new_simple(pw_main_loop_get_loop(worker.loop), name,
        pw_properties_new(PW_KEY_MEDIA_TYPE, "Audio", PW_KEY_MEDIA_CATEGORY, media_category,
            PW_KEY_MEDIA_ROLE, media_role, "media.class", media_class, PW_KEY_NODE_NAME, name,
            "node.description", description, "node.autoconnect", "false",
            "node.virtual", "true", "node.rate", node_rate,
            "openwave.owner", owner, NULL), &events, &worker);
    if (!worker.filter) goto done;
    /* A non-RT filter runs one graph cycle behind the data loop. The DSP port
     * default is a single buffer, which alternates ownership between the two
     * loops and can publish silence every other quantum. Require a ping-pong
     * pair on every port, with bounded sample storage. */
    uint8_t port_bytes[1024];
    struct spa_pod_builder port_builder = SPA_POD_BUILDER_INIT(port_bytes, sizeof(port_bytes));
    /* Avoid format.dsp's locked default buffer alternative: PipeWire 1.0 keeps
     * that alternative even when user buffer parameters are supplied. */
    const struct spa_pod *port_params[2];
    port_params[0] = spa_pod_builder_add_object(&port_builder,
        SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat,
        SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_audio),
        SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_dsp),
        SPA_FORMAT_AUDIO_format, SPA_POD_Id(SPA_AUDIO_FORMAT_DSP_F32));
    port_params[1] = spa_pod_builder_add_object(&port_builder,
        SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_buffers, SPA_POD_Int(2),
        SPA_PARAM_BUFFERS_blocks, SPA_POD_Int(1),
        SPA_PARAM_BUFFERS_size, SPA_POD_CHOICE_RANGE_Int((int32_t)(capacity * sizeof(float)),
            (int32_t)sizeof(float), (int32_t)(capacity * sizeof(float))),
        SPA_PARAM_BUFFERS_stride, SPA_POD_Int((int32_t)sizeof(float)));
    const char *positions[2] = {channels == 1 ? "MONO" : "FL", "FR"};
    for (unsigned channel = 0; channel < channels; channel++) {
        char input[32], output[32];
        snprintf(input, sizeof(input), "input_%s", positions[channel]);
        snprintf(output, sizeof(output), "output_%s", positions[channel]);
        worker.inputs[channel] = pw_filter_add_port(worker.filter, PW_DIRECTION_INPUT,
            PW_FILTER_PORT_FLAG_MAP_BUFFERS, sizeof(unsigned),
            pw_properties_new(PW_KEY_PORT_NAME, input,
                "audio.channel", positions[channel], NULL), port_params, 2);
        worker.outputs[channel] = pw_filter_add_port(worker.filter, PW_DIRECTION_OUTPUT,
            PW_FILTER_PORT_FLAG_MAP_BUFFERS, sizeof(unsigned),
            pw_properties_new(PW_KEY_PORT_NAME, output,
                "audio.channel", positions[channel], NULL), port_params, 2);
        if (!worker.inputs[channel] || !worker.outputs[channel]) goto done;
    }
    if (!pw_loop_add_signal(pw_main_loop_get_loop(worker.loop), SIGINT, quit, &worker) ||
        !pw_loop_add_signal(pw_main_loop_get_loop(worker.loop), SIGTERM, quit, &worker)) goto done;
    if (control) {
        struct pw_loop *loop = pw_main_loop_get_loop(worker.loop);
        service_timer = pw_loop_add_timer(loop, service, &worker);
        struct timespec tick = {.tv_nsec = 16000000};
        if (!service_timer || pw_loop_update_timer(loop, service_timer, &tick, &tick, false) < 0)
            goto done;
    }
    uint8_t bytes[1024];
    struct spa_pod_builder builder = SPA_POD_BUILDER_INIT(bytes, sizeof(bytes));
    const struct spa_pod *params[1] = {spa_process_latency_build(&builder,
        SPA_PARAM_ProcessLatency, &SPA_PROCESS_LATENCY_INFO_INIT(.rate = latency))};
    if (pw_filter_connect(worker.filter, 0, params, 1) < 0) goto done;
    worker.status = 0;
    pw_main_loop_run(worker.loop);
done:
    worker.stopping = 1;
    /* Opt-in aggregate transport evidence; never perform I/O in process(). */
    if (worker.diagnostics)
        fprintf(stderr, "filter transport: status=%d cycles=%" PRIu64
            " frames=%" PRIu64 " missing_inputs=%" PRIu64 " missing_outputs=%" PRIu64
            " first_input_cycle=%" PRIu64 " first_output_cycle=%" PRIu64
            " input_peak=%.9g output_peak=%.9g\n", worker.status, worker.cycles,
            worker.frames_seen, worker.missing_inputs, worker.missing_outputs,
            worker.first_input_cycle, worker.first_output_cycle,
            worker.input_peak, worker.output_peak);
    if (service_timer) pw_loop_destroy_source(pw_main_loop_get_loop(worker.loop), service_timer);
    if (worker.filter) pw_filter_destroy(worker.filter);
    pw_main_loop_destroy(worker.loop);
    pw_deinit();
    return worker.status;
}
