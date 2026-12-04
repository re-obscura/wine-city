/* Stand for the D3D12 host: drives dxil-spirv's C API the way vkd3d-proton's
 * vkd3d_shader_compile_dxil() does, with the knobs the host derives from the
 * root signature and device features exposed as env vars so a sweep is cheap.
 *
 *   OFW_RCW      root constant word count                (default 256)
 *   OFW_ROOTDESC root descriptor count                   (0/1, default 0)
 *   OFW_HEAP     1: bindless descriptor heap, 0: plain   (default 1)
 *   OFW_NSDI     1: attach NonSemantic debug info        (default 0)
 *   OFW_PRECISE  1: precise control (no fast math)       (default 0)
 *   OFW_ALIGN    min SSBO alignment                      (default 1)
 *   OFW_FULL     1: also add the option set vkd3d always adds
 */
#include "dxil_spirv_c.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdint.h>

static int heap = 1;

static void log_cb(void *userdata, dxil_spv_log_level level, const char *message)
{
    static const char *levels[] = { "DEBUG", "INFO", "WARN", "ERR" };
    (void)userdata;
    fprintf(stderr, "[%s] %s", level >= 0 && level < 4 ? levels[level] : "?", message);
}

static unsigned char *read_file(const char *path, size_t *size)
{
    FILE *f = fopen(path, "rb");
    unsigned char *data;
    long len;
    if (!f)
    {
        perror(path);
        return NULL;
    }
    fseek(f, 0, SEEK_END);
    len = ftell(f);
    fseek(f, 0, SEEK_SET);
    data = malloc((size_t)len);
    if (!data || fread(data, 1, (size_t)len, f) != (size_t)len)
    {
        fclose(f);
        free(data);
        return NULL;
    }
    fclose(f);
    *size = (size_t)len;
    return data;
}

static unsigned envu(const char *name, unsigned def)
{
    const char *s = getenv(name);
    return s ? (unsigned)strtoul(s, NULL, 0) : def;
}

static int kind_is_buffer(dxil_spv_resource_kind kind)
{
    return kind == DXIL_SPV_RESOURCE_KIND_RAW_BUFFER ||
           kind == DXIL_SPV_RESOURCE_KIND_STRUCTURED_BUFFER ||
           kind == DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER ||
           kind == DXIL_SPV_RESOURCE_KIND_TBUFFER ||
           kind == DXIL_SPV_RESOURCE_KIND_RT_ACCELERATION_STRUCTURE;
}

static void fill(dxil_spv_vulkan_binding *vk, const dxil_spv_d3d_binding *d3d)
{
    memset(vk, 0, sizeof(*vk));
    if (heap)
    {
        vk->bindless.use_heap = DXIL_SPV_TRUE;
        vk->bindless.heap_root_offset = 0;
        vk->set = 0;
        vk->binding = d3d->register_index == UINT32_MAX ? 0 : d3d->register_index;
    }
    else
    {
        vk->bindless.use_heap = DXIL_SPV_FALSE;
        vk->set = d3d->register_space == UINT32_MAX ? 0 : d3d->register_space;
        vk->binding = d3d->register_index == UINT32_MAX ? 0 : d3d->register_index;
    }
}

static unsigned root_srv = ~0u;

static dxil_spv_bool remap_srv(void *u, const dxil_spv_d3d_binding *d3d, dxil_spv_srv_vulkan_binding *vk)
{
    (void)u;
    memset(vk, 0, sizeof(*vk));
    if (d3d->register_index == root_srv && d3d->register_space == 1)
    {
        vk->buffer_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_BUFFER_DEVICE_ADDRESS;
        vk->buffer_binding.root_constant_index = 0;
        return DXIL_SPV_TRUE;
    }
    fill(&vk->buffer_binding, d3d);
    if (kind_is_buffer(d3d->kind))
        vk->buffer_binding.descriptor_type = (d3d->kind == DXIL_SPV_RESOURCE_KIND_TYPED_BUFFER ||
                                             d3d->kind == DXIL_SPV_RESOURCE_KIND_TBUFFER)
                ? DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_TEXEL_BUFFER
                : DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
    else
        vk->buffer_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY;
    return DXIL_SPV_TRUE;
}

static dxil_spv_bool remap_uav(void *u, const dxil_spv_uav_d3d_binding *d3d, dxil_spv_uav_vulkan_binding *vk)
{
    (void)u;
    memset(vk, 0, sizeof(*vk));
    fill(&vk->buffer_binding, &d3d->d3d_binding);
    vk->buffer_binding.descriptor_type = kind_is_buffer(d3d->d3d_binding.kind)
            ? DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO : DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_IDENTITY;
    if (d3d->has_counter)
    {
        vk->counter_binding = vk->buffer_binding;
        vk->counter_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_SSBO;
    }
    return DXIL_SPV_TRUE;
}

static dxil_spv_bool remap_cbv(void *u, const dxil_spv_d3d_binding *d3d, dxil_spv_cbv_vulkan_binding *vk)
{
    (void)u;
    memset(vk, 0, sizeof(*vk));
    vk->push_constant = DXIL_SPV_FALSE;
    fill(&vk->vulkan.uniform_binding, d3d);
    vk->vulkan.uniform_binding.descriptor_type = DXIL_SPV_VULKAN_DESCRIPTOR_TYPE_UBO;
    return DXIL_SPV_TRUE;
}

static dxil_spv_bool remap_sampler(void *u, const dxil_spv_d3d_binding *d3d, dxil_spv_vulkan_binding *vk)
{
    (void)u;
    fill(vk, d3d);
    return DXIL_SPV_TRUE;
}

int main(int argc, char **argv)
{
    dxil_spv_parsed_blob blob = NULL;
    dxil_spv_converter converter = NULL;
    dxil_spv_compiled_spirv compiled;
    unsigned char *data;
    size_t size;
    int ret = 1;
    const char *path = argv[1];

    if (argc < 2)
    {
        fprintf(stderr, "usage: %s <shader.dxil>\n", argv[0]);
        return 2;
    }

    heap = (int)envu("OFW_HEAP", 1);
    root_srv = envu("OFW_ROOTSRL", 255);

    data = read_file(path, &size);
    if (!data)
        return 2;

    dxil_spv_set_thread_log_callback(log_cb, NULL);

    if (dxil_spv_parse_dxil_blob(data, size, &blob) != DXIL_SPV_SUCCESS)
    {
        fprintf(stderr, "parse failed\n");
        goto out;
    }

    if (dxil_spv_create_converter(blob, &converter) != DXIL_SPV_SUCCESS)
    {
        fprintf(stderr, "create_converter failed\n");
        goto out;
    }

    dxil_spv_converter_set_root_constant_word_count(converter, envu("OFW_RCW", 256));
    dxil_spv_converter_set_root_descriptor_count(converter, envu("OFW_ROOTDESC", 0));
    dxil_spv_converter_set_srv_remapper(converter, remap_srv, NULL);
    dxil_spv_converter_set_uav_remapper(converter, remap_uav, NULL);
    dxil_spv_converter_set_cbv_remapper(converter, remap_cbv, NULL);
    dxil_spv_converter_set_sampler_remapper(converter, remap_sampler, NULL);

    if (envu("OFW_FULL", 1))
    {
        dxil_spv_option_compute_shader_derivatives deriv = { { DXIL_SPV_OPTION_COMPUTE_SHADER_DERIVATIVES } };
        dxil_spv_option_denorm_preserve_support denorm = { { DXIL_SPV_OPTION_DENORM_PRESERVE_SUPPORT } };
        dxil_spv_option_float8_support float8 = { { DXIL_SPV_OPTION_FLOAT8_SUPPORT } };
        dxil_spv_option_precise_control precise = { { DXIL_SPV_OPTION_PRECISE_CONTROL },
                envu("OFW_PRECISE", 0) ? DXIL_SPV_TRUE : DXIL_SPV_FALSE, DXIL_SPV_FALSE };
        dxil_spv_option_bindless_offset_buffer_layout bindless = { { DXIL_SPV_OPTION_BINDLESS_OFFSET_BUFFER_LAYOUT }, 0, 1, 2 };
        dxil_spv_option_sbt_descriptor_size_log2 sbt = { { DXIL_SPV_OPTION_SBT_DESCRIPTOR_SIZE_LOG2 }, 5, 4 };
        dxil_spv_option_subgroup_properties subgroup = { { DXIL_SPV_OPTION_SUBGROUP_PROPERTIES }, 0, 0 };
        dxil_spv_option_ssbo_alignment align = { { DXIL_SPV_OPTION_SSBO_ALIGNMENT }, envu("OFW_ALIGN", 1) };
        static dxil_spv_option_physical_storage_buffer psb = { { DXIL_SPV_OPTION_PHYSICAL_STORAGE_BUFFER }, DXIL_SPV_TRUE };
        dxil_spv_converter_add_option(converter, &deriv.base);
        dxil_spv_converter_add_option(converter, &denorm.base);
        dxil_spv_converter_add_option(converter, &float8.base);
        dxil_spv_converter_add_option(converter, &precise.base);
        dxil_spv_converter_add_option(converter, &bindless.base);
        dxil_spv_converter_add_option(converter, &sbt.base);
        dxil_spv_converter_add_option(converter, &subgroup.base);
        dxil_spv_converter_add_option(converter, &align.base);
        static dxil_spv_option_descriptor_heap_robustness dhr = { { DXIL_SPV_OPTION_DESCRIPTOR_HEAP_ROBUSTNESS }, DXIL_SPV_TRUE };
        static dxil_spv_option_legacy_structurizer leg = { { DXIL_SPV_OPTION_LEGACY_STRUCTURIZER }, DXIL_SPV_TRUE };
        if (envu("OFW_DHR", 0))
            dxil_spv_converter_add_option(converter, &dhr.base);
        if (envu("OFW_LEGACY", 0))
            dxil_spv_converter_add_option(converter, &leg.base);
        if (envu("OFW_PHYSBDA", 0))
            dxil_spv_converter_add_option(converter, &psb.base);
    }

    if (envu("OFW_NSDI", 0))
    {
        static dxil_spv_option_extended_non_semantic nsdi = { { DXIL_SPV_OPTION_EXTENDED_NON_SEMANTIC }, DXIL_SPV_TRUE };
        static const char root_sig[] = "RootSignature";
        dxil_spv_converter_add_option(converter, &nsdi.base);
        dxil_spv_converter_add_non_semantic_debug_info(converter, "RootSignature", root_sig, sizeof(root_sig));
    }

    if (dxil_spv_converter_run(converter) != DXIL_SPV_SUCCESS)
    {
        fprintf(stderr, "converter_run failed\n");
        goto out;
    }

    if (dxil_spv_converter_get_compiled_spirv(converter, &compiled) != DXIL_SPV_SUCCESS)
    {
        fprintf(stderr, "get_compiled_spirv failed\n");
        goto out;
    }

    printf("OK spirv %zu bytes\n", compiled.size);
    {
        const char *out = getenv("OFW_OUT");
        if (out)
        {
            FILE *o = fopen(out, "wb");
            if (o) { fwrite(compiled.data, 1, compiled.size, o); fclose(o); }
        }
    }
    ret = 0;

out:
    dxil_spv_converter_free(converter);
    dxil_spv_parsed_blob_free(blob);
    free(data);
    return ret;
}
