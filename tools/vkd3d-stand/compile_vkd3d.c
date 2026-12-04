/* Stand for the D3D12 host: feeds a dumped DXIL container to vkd3d-proton's
 * vkd3d_shader_compile_dxbc(), the exact entry point the D3D12 device uses.
 *
 * The real interface info comes from the game's root signature. This stand
 * synthesises a "typical" one: SM 6.6 bindless descriptor heap (the global heap
 * pseudo-binding vkd3d uses with VKD3D_SHADER_INTERFACE_HEAP_LOWERING) plus a
 * bindless table of registers 0..31 for every descriptor class, and one root
 * constant block. Usage: compile_vkd3d [--noheap] <file.dxil>
 */
#include <vkd3d_shader.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define MAXB 160

static struct vkd3d_shader_resource_binding bindings[MAXB];
static unsigned nbindings;

static void add_binding(enum vkd3d_shader_descriptor_type type, unsigned space, unsigned index,
        unsigned count, unsigned table, unsigned offset, unsigned flags)
{
    struct vkd3d_shader_resource_binding *b = &bindings[nbindings++];
    memset(b, 0, sizeof(*b));
    b->type = type;
    b->register_space = space;
    b->register_index = index;
    b->register_count = count;
    b->descriptor_table = table;
    b->descriptor_offset = offset;
    b->shader_visibility = VKD3D_SHADER_VISIBILITY_ALL;
    b->flags = flags;
    b->binding.set = 0;
    b->binding.binding = index;
}

int main(int argc, char **argv)
{
    struct vkd3d_shader_compile_arguments args;
    struct vkd3d_shader_code dxbc, spirv;
    struct vkd3d_shader_interface_info iface;
    struct vkd3d_shader_push_constant_buffer pushc;
    const char *path = NULL;
    unsigned flags = VKD3D_SHADER_INTERFACE_HEAP_LOWERING | VKD3D_SHADER_INTERFACE_INLINE_REDZONE_CBV;
    unsigned i;
    FILE *f;
    long len;
    int ret;

    for (i = 1; i < (unsigned)argc; i++)
    {
        if (!strcmp(argv[i], "--noheap"))
            flags = 0;
        else
            path = argv[i];
    }
    if (!path)
    {
        fprintf(stderr, "usage: %s [--noheap] <shader.dxil>\n", argv[0]);
        return 2;
    }

    f = fopen(path, "rb");
    if (!f)
    {
        perror(path);
        return 2;
    }
    fseek(f, 0, SEEK_END);
    len = ftell(f);
    fseek(f, 0, SEEK_SET);
    dxbc.code = malloc((size_t)len);
    dxbc.size = (size_t)len;
    if (fread((void *)dxbc.code, 1, (size_t)len, f) != (size_t)len)
        return 2;
    fclose(f);

    memset(&iface, 0, sizeof(iface));
    iface.flags = flags;
    iface.min_ssbo_alignment = 1;
    iface.stage = VK_SHADER_STAGE_COMPUTE_BIT;
    iface.descriptor_tables.offset = 0;
    iface.descriptor_tables.count = 1;

    /* Global heap pseudo-bindings (SM 6.6 resource/sampler descriptor heap). */
    add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_SRV, ~0u, ~0u, ~0u, 0, 0, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
    add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_UAV, ~0u, ~0u, ~0u, 0, 0, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
    add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_CBV, ~0u, ~0u, ~0u, 0, 0, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
    add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_SAMPLER, ~0u, ~0u, ~0u, 0, 0, VKD3D_SHADER_BINDING_FLAG_BINDLESS);

    /* One bindless table per class, registers 0..31, space 0. */
    for (i = 0; i < 32; i++)
    {
        unsigned ofs = i;
        add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_SRV, 0, i, 1, 0, ofs, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
        add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_UAV, 0, i, 1, 0, ofs, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
        add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_CBV, 0, i, 1, 0, ofs, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
        add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_SAMPLER, 0, i, 1, 0, ofs, VKD3D_SHADER_BINDING_FLAG_BINDLESS);
    }
    /* Root SRV t255 as a root descriptor (bound as raw VA / BDA). */
    add_binding(VKD3D_SHADER_DESCRIPTOR_TYPE_SRV, 0, 255, 1, 0, 0, 0);

    iface.bindings = bindings;
    iface.binding_count = nbindings;

    pushc.register_space = 0;
    pushc.register_index = 0;
    pushc.shader_visibility = VKD3D_SHADER_VISIBILITY_ALL;
    pushc.offset = 0;
    pushc.size = 64 * 4;
    iface.push_constant_buffers = &pushc;
    iface.push_constant_buffer_count = 1;

    memset(&args, 0, sizeof(args));
    args.target = VKD3D_SHADER_TARGET_SPIRV_VULKAN_1_0;
    args.min_subgroup_size = 32;
    args.max_subgroup_size = 64;

    ret = vkd3d_shader_compile_dxbc(&dxbc, &spirv, NULL, 0, &iface, &args);
    printf("ret=%d spirv=%zu\n", ret, spirv.size);
    vkd3d_shader_free_shader_code(&spirv);
    free((void *)dxbc.code);
    return ret ? 1 : 0;
}
