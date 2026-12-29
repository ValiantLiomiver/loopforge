/* SPDX-License-Identifier: GPL-3.0-or-later */
#include <clap/clap.h>
#include <clap/ext/audio-ports.h>
#include <clap/ext/params.h>
#include <clap/ext/state.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    clap_plugin_t plugin;
    double gain;
} gain_plugin;

static const char *features[] = { CLAP_PLUGIN_FEATURE_AUDIO_EFFECT, "utility", NULL };
static const clap_plugin_descriptor_t descriptor = {
    .clap_version = CLAP_VERSION_INIT,
    .id = "org.loopforge.fixture.gain",
    .name = "Loopforge Test Gain",
    .vendor = "Loopforge",
    .version = "1.0",
    .features = features,
};

static bool init(const clap_plugin_t *plugin) { return true; }
static void destroy(const clap_plugin_t *plugin) { free(plugin->plugin_data); }
static bool activate(const clap_plugin_t *plugin, double rate, uint32_t min, uint32_t max) {
    return rate > 0 && min > 0 && max >= min;
}
static void noop(const clap_plugin_t *plugin) {}
static uint32_t port_count(const clap_plugin_t *plugin, bool input) { return 1; }

static bool port_info(const clap_plugin_t *plugin, uint32_t index, bool input, clap_audio_port_info_t *info) {
    if (index != 0) return false;
    *info = (clap_audio_port_info_t) {
        .id = input ? 0 : 1,
        .flags = CLAP_AUDIO_PORT_IS_MAIN,
        .channel_count = 2,
        .port_type = CLAP_PORT_STEREO,
        .in_place_pair = CLAP_INVALID_ID,
    };
    return true;
}

static uint32_t parameter_count(const clap_plugin_t *plugin) { return 1; }
static bool parameter_info(const clap_plugin_t *plugin, uint32_t index, clap_param_info_t *info) {
    if (index != 0) return false;
    *info = (clap_param_info_t) {
        .id = 4,
        .name = "Gain",
        .min_value = 0.,
        .max_value = 4.,
        .default_value = 1.,
    };
    return true;
}

static bool value(const clap_plugin_t *plugin, clap_id id, double *out) {
    if (id != 4) return false;
    *out = ((gain_plugin *)plugin->plugin_data)->gain;
    return true;
}

static void flush(const clap_plugin_t *plugin, const clap_input_events_t *in, const clap_output_events_t *out) {
    gain_plugin *gain = plugin->plugin_data;
    for (uint32_t i = 0; i < in->size(in); ++i) {
        const clap_event_header_t *header = in->get(in, i);
        if (header->space_id == CLAP_CORE_EVENT_SPACE_ID && header->type == CLAP_EVENT_PARAM_VALUE) {
            const clap_event_param_value_t *parameter = (const clap_event_param_value_t *)header;
            if (parameter->param_id == 4) gain->gain = parameter->value;
        }
    }
}

static bool save(const clap_plugin_t *plugin, const clap_ostream_t *stream) {
    const gain_plugin *gain = plugin->plugin_data;
    return stream->write(stream, &gain->gain, sizeof gain->gain) == sizeof gain->gain;
}

static bool load(const clap_plugin_t *plugin, const clap_istream_t *stream) {
    gain_plugin *gain = plugin->plugin_data;
    return stream->read(stream, &gain->gain, sizeof gain->gain) == sizeof gain->gain;
}

static clap_process_status process(const clap_plugin_t *plugin, const clap_process_t *block) {
    flush(plugin, block->in_events, block->out_events);
    const gain_plugin *gain = plugin->plugin_data;
    if (gain->gain == 4.) _Exit(42);
    for (uint32_t channel = 0; channel < 2; ++channel) {
        for (uint32_t frame = 0; frame < block->frames_count; ++frame) {
            block->audio_outputs[0].data32[channel][frame] =
                block->audio_inputs[0].data32[channel][frame] * (float)gain->gain;
        }
    }
    return CLAP_PROCESS_CONTINUE;
}

static const void *extension(const clap_plugin_t *plugin, const char *id) {
    static const clap_plugin_audio_ports_t ports = { port_count, port_info };
    static const clap_plugin_params_t params = {
        .count = parameter_count,
        .get_info = parameter_info,
        .get_value = value,
        .flush = flush,
    };
    static const clap_plugin_state_t state = { save, load };
    if (!strcmp(id, CLAP_EXT_AUDIO_PORTS)) return &ports;
    if (!strcmp(id, CLAP_EXT_PARAMS)) return &params;
    if (!strcmp(id, CLAP_EXT_STATE)) return &state;
    return NULL;
}

static uint32_t count(const clap_plugin_factory_t *factory) { return 1; }
static const clap_plugin_descriptor_t *describe(const clap_plugin_factory_t *factory, uint32_t index) {
    return index == 0 ? &descriptor : NULL;
}

static const clap_plugin_t *create(const clap_plugin_factory_t *factory, const clap_host_t *host, const char *id) {
    if (strcmp(id, descriptor.id)) return NULL;
    gain_plugin *gain = calloc(1, sizeof *gain);
    if (!gain) return NULL;
    gain->gain = 1.;
    gain->plugin = (clap_plugin_t) {
        .desc = &descriptor,
        .plugin_data = gain,
        .init = init,
        .destroy = destroy,
        .activate = activate,
        .deactivate = noop,
        .start_processing = init,
        .stop_processing = noop,
        .reset = noop,
        .process = process,
        .get_extension = extension,
        .on_main_thread = noop,
    };
    return &gain->plugin;
}

static bool entry_init(const char *path) { return true; }
static void entry_deinit(void) {}
static const void *get_factory(const char *id) {
    static const clap_plugin_factory_t factory = { count, describe, create };
    return strcmp(id, CLAP_PLUGIN_FACTORY_ID) == 0 ? &factory : NULL;
}

CLAP_EXPORT const clap_plugin_entry_t clap_entry = {
    CLAP_VERSION_INIT, entry_init, entry_deinit, get_factory,
};
