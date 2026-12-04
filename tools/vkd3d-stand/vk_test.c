/* Does the native Vulkan driver stack-overflow on the SPIR-V that dxil-spirv
 * produces for these two shaders?  Creates a compute pipeline from a .spv. */
#include <vulkan/vulkan.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void *readfile(const char *p, size_t *n)
{
    FILE *f = fopen(p, "rb");
    if (!f) { perror(p); exit(2); }
    fseek(f, 0, SEEK_END); long l = ftell(f); fseek(f, 0, SEEK_SET);
    void *d = malloc(l);
    if (fread(d, 1, l, f) != (size_t)l) exit(2);
    fclose(f); *n = (size_t)l; return d;
}

/* A deliberately simple layout: bindings from OpDecorate, one descriptor type
 * per binding guessed from the type. NVIDIA compiles the module even if a
 * binding is unused by the layout. */
typedef struct { unsigned set, binding, type; } bind_t;

int main(int argc, char **argv)
{
    size_t size;
    const uint32_t *spv = readfile(argv[1], &size);
    size_t nwords = size / 4;

    bind_t binds[256];
    unsigned nbinds = 0;
    /* collect OpDecorate Binding/DescriptorSet */
    unsigned cur[2] = {0, 0};
    long lastbind = -1;
    for (size_t i = 5; i < nwords;)
    {
        unsigned wc = spv[i] >> 16, op = spv[i] & 0xffff;
        if (op == 71 && wc == 4) /* OpDecorate */
        {
            unsigned target = spv[i + 1], kind = spv[i + 2], val = spv[i + 3];
            if (kind == 33) { if (nbinds < 256) { binds[nbinds].binding = val; binds[nbinds].set = 0; binds[nbinds].type = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER; nbinds++; } }
        }
        i += wc;
    }
    (void)cur; (void)lastbind;

    VkApplicationInfo ai = { .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_3 };
    VkInstanceCreateInfo ici = { .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .pApplicationInfo = &ai };
    VkInstance inst;
    if (vkCreateInstance(&ici, NULL, &inst) != VK_SUCCESS) { fprintf(stderr, "instance failed\n"); return 3; }

    uint32_t count = 0;
    vkEnumeratePhysicalDevices(inst, &count, NULL);
    VkPhysicalDevice *pds = calloc(count, sizeof(*pds));
    vkEnumeratePhysicalDevices(inst, &count, pds);
    VkPhysicalDevice pd = pds[0];
    VkPhysicalDeviceProperties props;
    vkGetPhysicalDeviceProperties(pd, &props);
    printf("device: %s\n", props.deviceName);

    float prio = 1.0f;
    VkDeviceQueueCreateInfo qci = { .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &prio };
    VkDeviceCreateInfo dci = { .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qci };
    VkDevice dev;
    if (vkCreateDevice(pd, &dci, NULL, &dev) != VK_SUCCESS) { fprintf(stderr, "device failed\n"); return 3; }

    VkShaderModuleCreateInfo smci = { .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = spv };
    VkShaderModule mod;
    if (vkCreateShaderModule(dev, &smci, NULL, &mod) != VK_SUCCESS) { fprintf(stderr, "module failed\n"); return 3; }

    /* one set with the bindings we saw, all storage buffers */
    VkDescriptorSetLayoutBinding b[256];
    for (unsigned i = 0; i < nbinds; i++)
        b[i] = (VkDescriptorSetLayoutBinding){ .binding = binds[i].binding, .descriptorType = VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, .descriptorCount = 1, .stageFlags = VK_SHADER_STAGE_COMPUTE_BIT };
    VkDescriptorSetLayoutCreateInfo dslci = { .sType = VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = nbinds, .pBindings = b };
    VkDescriptorSetLayout dsl = VK_NULL_HANDLE;
    if (vkCreateDescriptorSetLayout(dev, &dslci, NULL, &dsl) != VK_SUCCESS) { fprintf(stderr, "dsl failed\n"); return 3; }

    VkPipelineLayoutCreateInfo plci = { .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &dsl };
    VkPipelineLayout pl;
    if (vkCreatePipelineLayout(dev, &plci, NULL, &pl) != VK_SUCCESS) { fprintf(stderr, "layout failed\n"); return 3; }

    VkComputePipelineCreateInfo cpci = { .sType = VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO,
        .stage = { .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = VK_SHADER_STAGE_COMPUTE_BIT, .module = mod, .pName = "main" },
        .layout = pl };
    VkPipeline pipe = VK_NULL_HANDLE;
    VkResult r = vkCreateComputePipelines(dev, VK_NULL_HANDLE, 1, &cpci, NULL, &pipe);
    printf("createComputePipelines -> %d (%s)\n", (int)r, r == VK_SUCCESS ? "ok" : "error");
    return 0;
}
