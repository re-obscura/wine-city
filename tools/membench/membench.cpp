// membench — experiments without the game on D3D12 (vkd3d-proton, discrete NVIDIA):
// CPU<->GPU memory placement, the price of a GPU read, visibility of writes in
// both directions, the cost of descriptors and of resolving "record -> catalog ->
// data" on a shader.
#define NOMINMAX
#include <windows.h>
#include <d3d12.h>
#include <dxgi1_4.h>
#include <intrin.h>
#include <stdio.h>
#include <stdint.h>
#include <string.h>
#include "shaders.h"

static ID3D12Device* dev;
static ID3D12Device1* dev1;
static ID3D12Device3* dev3;
static ID3D12Device13* dev13;
static ID3D12CommandQueue* queue;
static ID3D12CommandAllocator* alloc;
static ID3D12GraphicsCommandList* list;
static ID3D12Fence* fence;
static HANDLE ev;
static uint64_t fenceVal = 0, freq = 1;
static ID3D12RootSignature* root;
static ID3D12QueryHeap* qheap;
static ID3D12Resource* qresult;
static int qslot = 0;
static const int QSLOTS = 512;
static ID3D12Resource* cbUpload;
static uint8_t* cbPtr;
static D3D12_GPU_VIRTUAL_ADDRESS cbGpu;
static ID3D12Resource* outBuf, * outRead;
static D3D12_GPU_VIRTUAL_ADDRESS outGpu;
static ID3D12Resource* stage;
static uint8_t* stagePtr;
static const UINT64 BUF_BYTES = 128ull << 20;
static double now_us();
static const char* g_only = nullptr;   // a step name: do only that step
static double g_t0;
static void step(const char* what) { double n = now_us(); printf("  [%s: %.1f ms] %s\n", g_only ? g_only : "all", (n - g_t0) / 1e3, what); g_t0 = n; }
static bool want(const char* name) { return !g_only || strcmp(g_only, "all") == 0 || strcmp(g_only, name) == 0; }
static const UINT32 N = (UINT32)(BUF_BYTES / 4);

static bool hr_(HRESULT h, const char* what) {
  if (FAILED(h)) { printf("  FAIL %s: 0x%08lx\n", what, (unsigned long)h); return false; }
  return true;
}
#define HR(x) do { if (!hr_((x), #x)) return false; } while (0)
#define HRC(x) do { if (!hr_((x), #x)) return; } while (0)
template <class T> static void rel(T*& p) { if (p) { p->Release(); p = nullptr; } }

static double now_us() {
  LARGE_INTEGER t, f; QueryPerformanceCounter(&t); QueryPerformanceFrequency(&f);
  return (double)t.QuadPart * 1e6 / (double)f.QuadPart;
}
static void gpu_wait() {
  fenceVal++;
  queue->Signal(fence, fenceVal);
  if (fence->GetCompletedValue() < fenceVal) {
    fence->SetEventOnCompletion(fenceVal, ev);
    DWORD w = WaitForSingleObject(ev, 150000);
    if (w != WAIT_OBJECT_0) { HRESULT r = dev->GetDeviceRemovedReason(); printf("  FAIL: the GPU did not finish the command in 150 s (fence %llu of %llu, device removed reason 0x%08lx)\n", (unsigned long long)fence->GetCompletedValue(), (unsigned long long)fenceVal, (unsigned long)r); fflush(stdout); ExitProcess(3); }
  }
}

struct CBuf { UINT size, iters, mode, seed; };

// One compute run; returns the GPU time in nanoseconds.
static double run_gpu(ID3D12PipelineState* pso, ID3D12Resource* t0, ID3D12Resource* t1, ID3D12Resource* t2,
                      ID3D12Resource* uav, const CBuf& c, UINT groups) {
  _mm_sfence();
  alloc->Reset();
  list->Reset(alloc, nullptr);
  *(CBuf*)cbPtr = c;
  _mm_sfence();
  list->SetComputeRootSignature(root);
  list->SetPipelineState(pso);
  list->SetComputeRootShaderResourceView(0, t0->GetGPUVirtualAddress());
  if (t1) list->SetComputeRootShaderResourceView(1, t1->GetGPUVirtualAddress());
  if (t2) list->SetComputeRootShaderResourceView(2, t2->GetGPUVirtualAddress());
  list->SetComputeRootConstantBufferView(3, cbGpu);
  list->SetComputeRootUnorderedAccessView(4, uav->GetGPUVirtualAddress());
  int slot = qslot++ % QSLOTS;
  list->EndQuery(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
  list->Dispatch(groups, 1, 1);
  list->EndQuery(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
  list->ResolveQueryData(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, qresult, (UINT64)slot * 16);
  list->Close();
  ID3D12CommandList* lists[] = { list };
  queue->ExecuteCommandLists(1, lists);
  gpu_wait();
  // The shader's result goes to a readback in a separate list, outside the
  // measured interval: by then the buffer's advanced state has decayed to COMMON.
  alloc->Reset(); list->Reset(alloc, nullptr);
  list->CopyBufferRegion(outRead, 0, outBuf, 0, 65536);
  list->Close();
  queue->ExecuteCommandLists(1, lists);
  gpu_wait();
  uint64_t* q = nullptr;
  qresult->Map(0, nullptr, (void**)&q);
  UINT64 a = q[slot * 2], b = q[slot * 2 + 1];
  qresult->Unmap(0, nullptr);
  return (double)(b - a) * 1e9 / (double)freq;
}
static double run_best(ID3D12PipelineState* pso, ID3D12Resource* t0, ID3D12Resource* t1, ID3D12Resource* t2,
                       ID3D12Resource* uav, const CBuf& c, UINT groups, int reps) {
  double best = 1e300;
  for (int i = 0; i < reps; i++) { double t = run_gpu(pso, t0, t1, t2, uav, c, groups); if (t < best) best = t; }
  return best;
}
static UINT out_word(UINT i) {
  UINT v = 0;
  UINT* p = nullptr;
  outRead->Map(0, nullptr, (void**)&p);
  v = p[i];
  outRead->Unmap(0, nullptr);
  return v;
}

static ID3D12Resource* make_buffer(const D3D12_HEAP_PROPERTIES* props, D3D12_HEAP_FLAGS hf, UINT64 size,
                                   D3D12_RESOURCE_STATES state, D3D12_RESOURCE_FLAGS rf, const char* what) {
  D3D12_RESOURCE_DESC d;
  memset(&d, 0, sizeof(d));
  d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER; d.Width = size; d.Height = 1; d.DepthOrArraySize = 1; d.MipLevels = 1;
  d.Format = DXGI_FORMAT_UNKNOWN; d.SampleDesc.Count = 1; d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR; d.Flags = rf;
  ID3D12Resource* r = nullptr;
  HRESULT h = dev->CreateCommittedResource(props, hf, &d, state, nullptr, IID_PPV_ARGS(&r));
  if (!hr_(h, what)) return nullptr;
  D3D12_HEAP_PROPERTIES got; D3D12_HEAP_FLAGS gf;
  memset(&got, 0, sizeof(got)); memset(&gf, 0, sizeof(gf));
  if (SUCCEEDED(r->GetHeapProperties(&got, &gf)))
    printf("  [%s] heap type %d, cpu page %d, pool %d\n", what, (int)got.Type, (int)got.CPUPageProperty, (int)got.MemoryPoolPreference);
  return r;
}

static ID3D12PipelineState* pso(const unsigned char* cso, unsigned size, const char* what) {
  ID3D12PipelineState* p = nullptr;
  D3D12_COMPUTE_PIPELINE_STATE_DESC d;
  memset(&d, 0, sizeof(d));
  d.pRootSignature = root; d.CS.pShaderBytecode = cso; d.CS.BytecodeLength = size;
  if (!hr_(dev->CreateComputePipelineState(&d, IID_PPV_ARGS(&p)), what)) return nullptr;
  return p;
}

static inline UINT pattern(UINT i, UINT x) { return (i * 2654435761u) ^ (0x9e3779b9u ^ x); }
static D3D12_CPU_DESCRIPTOR_HANDLE at(D3D12_CPU_DESCRIPTOR_HANDLE h, INT i, UINT inc) { h.ptr += (SIZE_T)i * (SIZE_T)inc; return h; }

// The chain of dependent reads: element k sits at offset (k * 4096) bytes.
static const UINT CHAIN_STEP = 4096;
static const UINT CHAIN_N = (UINT)(BUF_BYTES / CHAIN_STEP);

static void fill_chain(UINT32* dst, UINT64 size) {
  UINT n = (UINT)(size / CHAIN_STEP);
  for (UINT k = 0; k < n; k++) dst[(k * (CHAIN_STEP / 4)) % (UINT)(size / 4)] = ((k + 1) % n) * CHAIN_STEP;
}
// Records for resolve: every 16 KB holds an offset inside the 16 MB catalog.
static void fill_records(UINT32* dst, UINT64 size, UINT dir_bytes) {
  for (UINT64 off = 0; off + 4 <= size; off += 16384) dst[off / 4] = (UINT)(((off / 16384) * 977 * 64) % dir_bytes);
}

static ID3D12Resource* dirBuf = nullptr;    // 16 MB of VRAM: the catalog
static ID3D12Resource* dataBuf = nullptr;   // 16 MB of VRAM: the data
static ID3D12PipelineState *psoSum, *psoChase, *psoResolve, *psoWriter, *psoBindless;

static void probe(const char* name, ID3D12Resource* buf, UINT32* mapped, bool gpu_write, bool via_stage) {
  printf("== %s ==\n", name);
  if (!buf) { printf("  (buffer not created)\n"); return; }
  g_t0 = now_us();
  const UINT CHECK = 2u << 20;                     // checksum: the first 2 MB, every 256 bytes
  const UINT NS = (CHECK / 4) / 64;
  UINT32 expected = 0;
  if (want("cpuwrite")) {
    double t0 = now_us();
    if (mapped) { for (UINT i = 0; i < N; i++) mapped[i] = pattern(i, 0); _mm_sfence(); }
    else { for (UINT i = 0; i < N; i++) ((UINT32*)stagePtr)[i] = pattern(i, 0); _mm_sfence(); }
    double tw = now_us() - t0;
    double tcp = 0;
    if (via_stage) {
      t0 = now_us();
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyBufferRegion(buf, 0, stage, 0, BUF_BYTES);
      list->Close();
      ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists); gpu_wait();
      tcp = now_us() - t0;
    }
    double tr = 0;
    if (mapped) {
      t0 = now_us();
      UINT32 s = 0;
      for (UINT i = 0; i < (16u << 20) / 4; i++) s += mapped[i];
      tr = now_us() - t0;
      if (s == 0x12345678) printf(" ");
    }
    printf("  CPU write: %.1f GB/s%s", (BUF_BYTES / 1e9) / (tw * 1e-6), via_stage ? " (into staging)" : "");
    if (via_stage) printf("; staging -> buffer copy: %.2f GB/s", (BUF_BYTES / 1e9) / (tcp * 1e-6));
    printf("\n  CPU read of 16 MB: %.2f GB/s\n", mapped ? ((16u << 20) / 1e9) / (tr * 1e-6) : 0.0);
    step("CPU write and read");
  }
  // Bandwidth — and warm-up: the first dispatches of a process run on idle clocks and a Gen1 link.
  for (int warm = 0; warm < 6; warm++) run_gpu(psoSum, buf, nullptr, nullptr, outBuf, CBuf{(UINT)BUF_BYTES, 8, 0, 0}, 64);
  if (want("bw")) {
    double bw = run_best(psoSum, buf, nullptr, nullptr, outBuf, CBuf{(UINT)BUF_BYTES, 2, 0, 0}, 64, 3);
    printf("  GPU reads a stream: %.1f GB/s (%.3f ms per 256 MB)\n", (2.0 * 134217728.0) / bw, bw / 1e6);
    step("GPU read bandwidth");
  }
  if (want("fresh")) {
    for (UINT k = 0; k < NS; k++) expected += pattern(k * 64, 0x55AA55AAu) * (k + 1);
    if (mapped) { for (UINT i = 0; i < N; i++) mapped[i] = pattern(i, 0x55AA55AAu); _mm_sfence(); }
    else {
      for (UINT i = 0; i < N; i++) ((UINT32*)stagePtr)[i] = pattern(i, 0x55AA55AAu); _mm_sfence();
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyBufferRegion(buf, 0, stage, 0, BUF_BYTES);
      list->Close();
      ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists); gpu_wait();
    }
    UINT32 got = 0; double t = 0;
    for (int rep = 0; rep < 2; rep++) { t = run_gpu(psoSum, buf, nullptr, nullptr, outBuf, CBuf{CHECK, 0, 1, 0}, 1); got = out_word(0); if (got == expected) break; }
    printf("  the GPU sees a CPU write (with no flush at all): %s (GPU %.0f us on 2 MB by one thread; sum %s: got 0x%08x, expected 0x%08x)\n", got == expected ? "YES" : "NO", t / 1e3, got == expected ? "matched" : "did not match", got, expected);
    step("visibility of a CPU write to the GPU");
  }
  if (want("chase") || want("rec")) {
    if (mapped) { fill_chain(mapped, BUF_BYTES); _mm_sfence(); }
    else {
      fill_chain((UINT32*)stagePtr, BUF_BYTES); _mm_sfence();
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyBufferRegion(buf, 0, stage, 0, BUF_BYTES);
      list->Close();
      ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists); gpu_wait();
    }
  }
  if (want("chase")) {
    double lat = run_best(psoChase, buf, nullptr, nullptr, outBuf, CBuf{(UINT)BUF_BYTES, 8192, 0, 0}, 1, 5) / 8192.0;
    printf("  dependent GPU read: %.0f ns\n", lat);
    {
      // Chain: record k sits at (k * 4096) bytes and points at (k+1) % n. Starting at 0:
      // over 8192 steps the sum is 4096 * (1 + ... + 8192) mod 2^32, the end is (8192 % n) * 4096.
      run_gpu(psoChase, buf, nullptr, nullptr, outBuf, CBuf{(UINT)BUF_BYTES, 8192, 0, 0}, 1);
      UINT32 ga = out_word(0), gi = out_word(1);
      UINT64 sum = (UINT64)8192ull * 8193ull / 2ull;
      UINT32 ea = (UINT32)((UINT64)CHAIN_STEP * (sum & 0xFFFFFFFFull)), ei = (8192u % CHAIN_N) * CHAIN_STEP;
      printf("  the GPU read what the CPU wrote and returned the result: %s (sum 0x%08x, expected 0x%08x; end %u, expected %u)\n", (ga == ea && gi == ei) ? "YES" : "NO", ga, ea, gi, ei);
    }
    step("chain of dependent reads");
  }
  if (want("rec")) {
    if (mapped) { fill_records(mapped, BUF_BYTES, 16u << 20); _mm_sfence(); }
    else {
      fill_records((UINT32*)stagePtr, BUF_BYTES, 16u << 20); _mm_sfence();
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyBufferRegion(buf, 0, stage, 0, BUF_BYTES);
      list->Close();
      ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists); gpu_wait();
    }
    double rec = run_best(psoResolve, buf, dirBuf, nullptr, outBuf, CBuf{(UINT)BUF_BYTES, 8192, 0, 0}, 1, 5) / 8192.0;
    printf("  dependent read of a record -> VRAM catalog: %.0f ns\n", rec);
    step("record -> catalog");
  }
  if (want("gpuwrite")) {
    if (!gpu_write) printf("  the GPU writes: no (forbidden for this heap type)\n");
    else if (mapped) {
      double best = 1e300; int seen = 0;
      for (int rep = 0; rep < 8; rep++) {
        UINT seed = 0xA5A50000u + rep * 7919u;
        mapped[256] = 0; _mm_sfence();
        alloc->Reset(); list->Reset(alloc, nullptr);
        list->SetComputeRootSignature(root); list->SetPipelineState(psoWriter);
        list->SetComputeRootUnorderedAccessView(4, buf->GetGPUVirtualAddress());
        list->SetComputeRootConstantBufferView(3, cbGpu);
        *(CBuf*)cbPtr = CBuf{(UINT)BUF_BYTES, 0, 0, seed}; _mm_sfence();
        list->Dispatch(1, 1, 1);
        list->Close();
        double t1 = now_us();
        ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists);
        double dt = -1;
        for (int spin = 0; spin < 6000000; spin++) {
          if (mapped[256] == seed) { dt = now_us() - t1; break; }
          _mm_pause();
        }
        gpu_wait();
        bool ok = true;
        for (UINT k = 0; k < 256; k++) if (mapped[k] != seed + k) ok = false;
        if (dt < 0) { printf("  GPU -> CPU: THE WRITE IS NOT SEEN for ~0.5 s (after the fence: [256]=0x%08x, expected 0x%08x)\n", mapped[256], seed); break; }
        if (dt < best) best = dt;
        seen++;
        if (!ok) printf("  GPU -> CPU: the data is wrong when 256 values are checked\n");
      }
      if (seen) printf("  GPU -> CPU without a copy: visible after %.1f us (best of %d; includes sending the command)\n", best, seen);
    } else {
      double best = 1e300;
      for (int rep = 0; rep < 8; rep++) {
        UINT seed = 0xA5A50000u + rep * 7919u;
        alloc->Reset(); list->Reset(alloc, nullptr);
        list->SetComputeRootSignature(root); list->SetPipelineState(psoWriter);
        list->SetComputeRootUnorderedAccessView(4, buf->GetGPUVirtualAddress());
        list->SetComputeRootConstantBufferView(3, cbGpu);
        *(CBuf*)cbPtr = CBuf{(UINT)BUF_BYTES, 0, 0, seed}; _mm_sfence();
        list->Dispatch(1, 1, 1);
        list->Close();
        double t1 = now_us();
        ID3D12CommandList* lists[] = { list }; queue->ExecuteCommandLists(1, lists); gpu_wait();
        alloc->Reset(); list->Reset(alloc, nullptr);
        list->CopyBufferRegion(outRead, 0, buf, 0, 4096);
        list->Close();
        queue->ExecuteCommandLists(1, lists); gpu_wait();
        double dt = now_us() - t1;
        UINT32* p = nullptr; outRead->Map(0, nullptr, (void**)&p);
        bool ok = p[256] == seed;
        if (!ok && rep == 0) printf("  (after the readback: [0]=0x%08x [255]=0x%08x [256]=0x%08x, expected 0x%08x)\n", p[0], p[255], p[256], seed);
        outRead->Unmap(0, nullptr);
        if (dt < best) best = dt;
        if (!ok) break;
      }
      printf("  GPU -> CPU through a 4 KB readback: %.1f us (best of 8)\n", best);
    }
    step("GPU write -> CPU");
  }
}

int main(int argc, char** argv) {
  setvbuf(stdout, nullptr, _IONBF, 0);
  g_t0 = now_us();
  if (argc > 1) g_only = argv[1];
  setvbuf(stderr, nullptr, _IONBF, 0);
  printf("membench: device\n");
  IDXGIFactory4* factory = nullptr;
  HR(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
  IDXGIAdapter1* adapter = nullptr;
  for (UINT i = 0; factory->EnumAdapters1(i, &adapter) != DXGI_ERROR_NOT_FOUND; i++) {
    DXGI_ADAPTER_DESC1 d; adapter->GetDesc1(&d);
    if (d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) { adapter->Release(); adapter = nullptr; continue; }
    char name[256]; WideCharToMultiByte(CP_UTF8, 0, d.Description, -1, name, sizeof(name), nullptr, nullptr);
    printf("  adapter %u: %s, VRAM %.0f MB\n", i, name, (double)d.DedicatedVideoMemory / 1048576.0);
    break;
  }
  D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_0};
  bool made = false;
  for (D3D_FEATURE_LEVEL l : levels) if (SUCCEEDED(D3D12CreateDevice(adapter, l, IID_PPV_ARGS(&dev)))) { printf("  D3D12, feature level %.1f\n", ((UINT)l >> 12) + ((UINT)l & 0xFFF) / 4096.0); made = true; break; }
  if (!made) { printf("  FAIL: D3D12CreateDevice\n"); return 1; }
  dev->QueryInterface(IID_PPV_ARGS(&dev1));
  dev->QueryInterface(IID_PPV_ARGS(&dev3));
  dev->QueryInterface(IID_PPV_ARGS(&dev13));
  printf("  ID3D12Device1: %s, Device3: %s, Device13: %s\n", dev1 ? "yes" : "no", dev3 ? "yes" : "no", dev13 ? "yes" : "no");
  D3D12_FEATURE_DATA_D3D12_OPTIONS opt; memset(&opt, 0, sizeof(opt));
  if (SUCCEEDED(dev->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, &opt, sizeof(opt))))
    printf("  ResourceBindingTier %d, ResourceHeapTier %d, TiledResourcesTier %d\n", (int)opt.ResourceBindingTier, (int)opt.ResourceHeapTier, (int)opt.TiledResourcesTier);

  D3D12_COMMAND_QUEUE_DESC qd; memset(&qd, 0, sizeof(qd)); qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
  HR(dev->CreateCommandQueue(&qd, IID_PPV_ARGS(&queue)));
  HR(dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc)));
  HR(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc, nullptr, IID_PPV_ARGS(&list)));
  list->Close();
  HR(dev->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)));
  ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
  queue->GetTimestampFrequency(&freq);

  D3D12_DESCRIPTOR_RANGE range; memset(&range, 0, sizeof(range));
  range.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV; range.NumDescriptors = 1; range.BaseShaderRegister = 3;
  D3D12_ROOT_PARAMETER rp[6]; memset(rp, 0, sizeof(rp));
  for (int i = 0; i < 3; i++) { rp[i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_SRV; rp[i].Descriptor.ShaderRegister = (UINT)i; rp[i].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL; }
  rp[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV; rp[3].Descriptor.ShaderRegister = 0; rp[3].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
  rp[4].ParameterType = D3D12_ROOT_PARAMETER_TYPE_UAV; rp[4].Descriptor.ShaderRegister = 0; rp[4].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
  rp[5].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE; rp[5].DescriptorTable.NumDescriptorRanges = 1; rp[5].DescriptorTable.pDescriptorRanges = &range; rp[5].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
  D3D12_ROOT_SIGNATURE_DESC rsd; memset(&rsd, 0, sizeof(rsd));
  rsd.NumParameters = 6; rsd.pParameters = rp; rsd.Flags = D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED;
  ID3DBlob *sig = nullptr, *err = nullptr;
  HR(D3D12SerializeRootSignature(&rsd, D3D_ROOT_SIGNATURE_VERSION_1, &sig, &err));
  if (err) { printf("  root signature error: %s\n", (const char*)err->GetBufferPointer()); }
  HR(dev->CreateRootSignature(0, sig->GetBufferPointer(), sig->GetBufferSize(), IID_PPV_ARGS(&root)));

  D3D12_QUERY_HEAP_DESC qh; memset(&qh, 0, sizeof(qh));
  qh.Type = D3D12_QUERY_HEAP_TYPE_TIMESTAMP; qh.Count = 2;
  HR(dev->CreateQueryHeap(&qh, IID_PPV_ARGS(&qheap)));
  {
    D3D12_HEAP_PROPERTIES up; memset(&up, 0, sizeof(up)); up.Type = D3D12_HEAP_TYPE_UPLOAD;
    D3D12_HEAP_PROPERTIES rb; memset(&rb, 0, sizeof(rb)); rb.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_HEAP_PROPERTIES df; memset(&df, 0, sizeof(df)); df.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC d; memset(&d, 0, sizeof(d));
    d.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER; d.Width = 65536; d.Height = 1; d.DepthOrArraySize = 1; d.MipLevels = 1;
    d.Format = DXGI_FORMAT_UNKNOWN; d.SampleDesc.Count = 1; d.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    HR(dev->CreateCommittedResource(&up, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&cbUpload)));
    cbUpload->Map(0, nullptr, (void**)&cbPtr); cbGpu = cbUpload->GetGPUVirtualAddress();
    HR(dev->CreateCommittedResource(&rb, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&outRead)));
    d.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    HR(dev->CreateCommittedResource(&df, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&outBuf)));
    outGpu = outBuf->GetGPUVirtualAddress();
    d.Flags = D3D12_RESOURCE_FLAG_NONE; d.Width = QSLOTS * 16;
    HR(dev->CreateCommittedResource(&rb, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&qresult)));
    d.Width = BUF_BYTES;
    HR(dev->CreateCommittedResource(&up, D3D12_HEAP_FLAG_NONE, &d, D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&stage)));
    stage->Map(0, nullptr, (void**)&stagePtr);
    // catalog and data in VRAM
    D3D12_HEAP_PROPERTIES L1; memset(&L1, 0, sizeof(L1)); L1.Type = D3D12_HEAP_TYPE_DEFAULT;
    dirBuf = make_buffer(&L1, D3D12_HEAP_FLAG_NONE, 16u << 20, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "dir");
    dataBuf = make_buffer(&L1, D3D12_HEAP_FLAG_NONE, 16u << 20, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "data");
    for (UINT i = 0; i < (16u << 20) / 4; i++) ((UINT32*)stagePtr)[i] = ((UINT)(i * 7919u) % (16u << 20)) & ~3u;
    alloc->Reset(); list->Reset(alloc, nullptr);
    list->CopyBufferRegion(dirBuf, 0, stage, 0, 16u << 20);
    list->CopyBufferRegion(dataBuf, 0, stage, 0, 16u << 20);
    list->Close(); ID3D12CommandList* ls[] = { list }; queue->ExecuteCommandLists(1, ls); gpu_wait();
  }
  psoSum = pso(g_sum_cso, g_sum_cso_size, "sum");
  psoChase = pso(g_chase_cso, g_chase_cso_size, "chase");
  psoResolve = pso(g_resolve_cso, g_resolve_cso_size, "resolve");
  psoWriter = pso(g_writer_cso, g_writer_cso_size, "writer");
  psoBindless = pso(g_bindless_cso, g_bindless_cso_size, "bindless");
  if (!psoSum || !psoChase || !psoResolve || !psoWriter) { printf("FAIL: shaders\n"); return 1; }

  printf("\nmembench: memory placements (a %llu MB buffer); step: %s\n", (unsigned long long)(BUF_BYTES >> 20), g_only ? g_only : "all");
  {
    // "placement:<name>": one placement only, all of its steps; otherwise — all placements, a step by selector
    const char* only = g_only && strncmp(g_only, "placement:", 10) == 0 ? g_only + 10 : nullptr;
    if (only) g_only = nullptr;
    auto pick = [&](const char* id) { return !only || strcmp(only, id) == 0; };
    D3D12_HEAP_PROPERTIES p; D3D12_RESOURCE_DESC bd; memset(&bd, 0, sizeof(bd));
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER; bd.Width = BUF_BYTES; bd.Height = 1; bd.DepthOrArraySize = 1; bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN; bd.SampleDesc.Count = 1; bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR; bd.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    auto custom = [&](D3D12_CPU_PAGE_PROPERTY page, D3D12_MEMORY_POOL pool, const char* title, bool gpu_write) {
      memset(&p, 0, sizeof(p)); p.Type = D3D12_HEAP_TYPE_CUSTOM; p.CPUPageProperty = page; p.MemoryPoolPreference = pool; p.CreationNodeMask = 1; p.VisibleNodeMask = 1;
      ID3D12Resource* b = make_buffer(&p, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, BUF_BYTES, D3D12_RESOURCE_STATE_COMMON, bd.Flags, title);
      UINT32* m = nullptr;
      if (b) { HRESULT h = b->Map(0, nullptr, (void**)&m); if (FAILED(h)) { printf("  FAIL Map: 0x%08lx\n", (unsigned long)h); m = nullptr; } }
      probe(title, b, m, gpu_write && m != nullptr, false);
      if (m) b->Unmap(0, nullptr);
      rel(b);
    };
    if (pick("UPLOAD")) {
      memset(&p, 0, sizeof(p)); p.Type = D3D12_HEAP_TYPE_UPLOAD;
      ID3D12Resource* b = make_buffer(&p, D3D12_HEAP_FLAG_NONE, BUF_BYTES, D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE, "UPLOAD");
      UINT32* m = nullptr;
      if (b) b->Map(0, nullptr, (void**)&m);
      probe("UPLOAD (staging: write-combine RAM)", b, m, false, false);
      if (m) b->Unmap(0, nullptr);
      rel(b);
    }
    if (pick("WC")) custom(D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE, D3D12_MEMORY_POOL_L0, "CUSTOM WC L0 (write-combine RAM)", true);
    if (pick("L1")) custom(D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE, D3D12_MEMORY_POOL_L1, "CUSTOM WC L1 (VRAM through the BAR)", true);
    if (pick("WB")) custom(D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_MEMORY_POOL_L0, "CUSTOM WB L0 (write-back RAM)", true);
    if (pick("VRAM")) {
      memset(&p, 0, sizeof(p)); p.Type = D3D12_HEAP_TYPE_DEFAULT;
      ID3D12Resource* b = make_buffer(&p, D3D12_HEAP_FLAG_NONE, BUF_BYTES, D3D12_RESOURCE_STATE_COMMON, bd.Flags, "DEFAULT");
      probe("DEFAULT (VRAM)", b, nullptr, true, true);
      rel(b);
    }
    if (pick("EXIST") && (dev13 || dev3)) {
      DWORD prots[] = {PAGE_READWRITE, PAGE_WRITECOMBINE};
      const char* pn[] = {"READWRITE", "WRITECOMBINE"};
      for (int v = 0; v < 2; v++) {
        void* mem = VirtualAlloc(nullptr, (SIZE_T)BUF_BYTES, MEM_COMMIT | MEM_RESERVE | 0x200000u /* MEM_WRITE_WATCH, like the port */, prots[v]);
        if (!mem) { printf("== EXISTING %s: VirtualAlloc FAIL %lu ==\n", pn[v], GetLastError()); continue; }
        ID3D12Heap* heap = nullptr; HRESULT h;
        if (dev13) h = dev13->OpenExistingHeapFromAddress1(mem, (SIZE_T)BUF_BYTES, IID_PPV_ARGS(&heap));
        else h = dev3->OpenExistingHeapFromAddress(mem, IID_PPV_ARGS(&heap));
        printf("== EXISTING %s: an opened heap on VirtualAlloc memory (OpenExistingHeapFromAddress%s): 0x%08lx ==\n", pn[v], dev13 ? "1" : "", (unsigned long)h);
        if (heap) {
          ID3D12Resource* b = nullptr;
          D3D12_RESOURCE_DESC d2 = bd; d2.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS | D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER;
          h = dev->CreatePlacedResource(heap, 0, &d2, D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&b));
          printf("  placed buffer: 0x%08lx\n", (unsigned long)h);
          if (b) {
            UINT32* m = nullptr;
            h = b->Map(0, nullptr, (void**)&m);
            printf("  Map: 0x%08lx, pointer %s the original (offset %+lld bytes)\n", (unsigned long)h, m ? (m == (UINT32*)mem ? "equal to" : "NOT equal to") : "-", m ? (long long)((char*)m - (char*)mem) : 0LL);
            probe("EXISTING (the title's memory opened as a heap)", b, m, m != nullptr, false);
            if (m) b->Unmap(0, nullptr);
            rel(b);
          }
          rel(heap);
        }
        VirtualFree(mem, 0, MEM_RELEASE);
      }
    }
    if (only) g_only = "none";
  }
  printf("\nmembench: the record -> catalog -> data chain, all in VRAM, one thread\n");
  if (want("chain")) {
    D3D12_HEAP_PROPERTIES vram; memset(&vram, 0, sizeof(vram)); vram.Type = D3D12_HEAP_TYPE_DEFAULT;
    ID3D12Resource* recBuf = make_buffer(&vram, D3D12_HEAP_FLAG_NONE, 16u << 20, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "records");
    if (recBuf) {
      fill_records((UINT32*)stagePtr, 16u << 20, 16u << 20);
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyBufferRegion(recBuf, 0, stage, 0, 16u << 20);
      list->Close(); ID3D12CommandList* ls[] = { list }; queue->ExecuteCommandLists(1, ls); gpu_wait();
      CBuf c = {(16u << 20), 8192, 0, 0};
      double a = run_best(psoResolve, recBuf, dirBuf, dataBuf, outBuf, c, 1, 5) / 8192.0;
      c.mode = 1; double b = run_best(psoResolve, recBuf, dirBuf, dataBuf, outBuf, c, 1, 5) / 8192.0;
      c.mode = 2; double d = run_best(psoResolve, recBuf, dirBuf, dataBuf, outBuf, c, 1, 5) / 8192.0;
      printf("  1 dependent load: %.0f ns; 2: %.0f ns (+%.0f); 3: %.0f ns (+%.0f)\n", a, b, b - a, d, d - b);
      rel(recBuf);
    }
  }

  printf("\nmembench: descriptors\n");
  if (want("desc")) {
    const UINT NB = 1000000;   // vkd3d-proton refuses 1,048,576
    ID3D12DescriptorHeap *sv = nullptr, *staging = nullptr;
    D3D12_DESCRIPTOR_HEAP_DESC hd; memset(&hd, 0, sizeof(hd));
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV; hd.NumDescriptors = NB; hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    HRESULT hs = dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&sv));
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_NONE;
    HRESULT ht = dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&staging));
    printf("  heaps of 1,000,000 descriptors: shader-visible 0x%08lx, staging 0x%08lx, step %u bytes\n", (unsigned long)hs, (unsigned long)ht, dev->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV));
    hd.NumDescriptors = 1 << 21;
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    ID3D12DescriptorHeap* big = nullptr;
    HRESULT hb = dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&big));
    printf("  a heap of 2,097,152 descriptors: 0x%08lx\n", (unsigned long)hb);
    rel(big);
    if (sv && staging) {
      UINT inc = dev->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
      D3D12_CPU_DESCRIPTOR_HANDLE svc = sv->GetCPUDescriptorHandleForHeapStart();
      D3D12_CPU_DESCRIPTOR_HANDLE stc = staging->GetCPUDescriptorHandleForHeapStart();
      // a 256x256 RGBA8 texture, 8 mips
      D3D12_RESOURCE_DESC td; memset(&td, 0, sizeof(td));
      td.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; td.Width = 256; td.Height = 256; td.DepthOrArraySize = 1; td.MipLevels = 8;
      td.Format = DXGI_FORMAT_R8G8B8A8_UNORM; td.SampleDesc.Count = 1;
      D3D12_HEAP_PROPERTIES dp; memset(&dp, 0, sizeof(dp)); dp.Type = D3D12_HEAP_TYPE_DEFAULT;
      ID3D12Resource* tex = nullptr;
      HR(dev->CreateCommittedResource(&dp, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&tex)));
      D3D12_SHADER_RESOURCE_VIEW_DESC svd; memset(&svd, 0, sizeof(svd));
      svd.Format = DXGI_FORMAT_UNKNOWN; svd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D; svd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING; svd.Texture2D.MipLevels = 8;
      D3D12_CONSTANT_BUFFER_VIEW_DESC cbd; memset(&cbd, 0, sizeof(cbd)); cbd.SizeInBytes = 256; cbd.BufferLocation = outGpu;
      const UINT COUNT = 200000;
      double t0, ns;
      t0 = now_us();
      for (UINT i = 0; i < COUNT; i++) dev->CreateShaderResourceView(tex, &svd, at(svc, (INT)(i % 1000), inc));
      ns = (now_us() - t0) * 1e3 / COUNT;
      printf("  CreateShaderResourceView (texture, shader-visible): %.0f ns\n", ns);
      t0 = now_us();
      for (UINT i = 0; i < COUNT; i++) { svd.Texture2D.MostDetailedMip = i % 8; dev->CreateShaderResourceView(tex, &svd, at(svc, (INT)(2000 + i % 1000), inc)); }
      ns = (now_us() - t0) * 1e3 / COUNT;
      printf("  CreateShaderResourceView with a different mip (shader-visible): %.0f ns\n", ns);
      t0 = now_us();
      for (UINT i = 0; i < COUNT; i++) dev->CreateConstantBufferView(&cbd, at(svc, (INT)(4000 + i % 1000), inc));
      printf("  CreateConstantBufferView (shader-visible): %.0f ns\n", (now_us() - t0) * 1e3 / COUNT);
      D3D12_CPU_DESCRIPTOR_HANDLE src = at(stc, 0, inc);
      dev->CreateShaderResourceView(tex, &svd, src);
      t0 = now_us();
      for (UINT i = 0; i < COUNT; i++) dev->CopyDescriptorsSimple(1, at(svc, (INT)(6000 + i % 1000), inc), src, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
      printf("  CopyDescriptorsSimple(1) staging -> shader-visible: %.0f ns\n", (now_us() - t0) * 1e3 / COUNT);
      D3D12_CPU_DESCRIPTOR_HANDLE inheap = at(svc, 2000, inc);
      t0 = now_us();
      for (UINT i = 0; i < COUNT; i++) dev->CopyDescriptorsSimple(1, at(svc, (INT)(8000 + i % 1000), inc), inheap, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
      printf("  CopyDescriptorsSimple(1) inside shader-visible: %.0f ns\n", (now_us() - t0) * 1e3 / COUNT);
      D3D12_CPU_DESCRIPTOR_HANDLE srcs[64]; UINT szs[64] = {0};
      for (int k = 0; k < 64; k++) srcs[k] = at(stc, 100 + k, inc);
      szs[0] = 64;
      for (int k = 0; k < 64; k++) dev->CreateShaderResourceView(tex, &svd, srcs[k]);
      t0 = now_us();
      for (UINT i = 0; i < COUNT / 64; i++) {
        D3D12_CPU_DESCRIPTOR_HANDLE dst = at(svc, (INT)(10000 + (i % 1000) * 64), inc);
        dev->CopyDescriptors(1, &dst, szs, 1, srcs, szs, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
      }
      printf("  CopyDescriptors(64): %.0f ns per descriptor\n", (now_us() - t0) * 1e3 / COUNT);
      rel(tex);
    }
    rel(sv); rel(staging);
  }

  printf("\nmembench: a texture by index from a record (bindless, SM 6.6), one thread\n");
  if (psoBindless && want("bindless")) {
    ID3D12DescriptorHeap* dh = nullptr;
    D3D12_DESCRIPTOR_HEAP_DESC hd; memset(&hd, 0, sizeof(hd));
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV; hd.NumDescriptors = 4096; hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    if (hr_(dev->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&dh)), "descriptor heap")) {
      UINT inc = dev->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
      D3D12_HEAP_PROPERTIES vram; memset(&vram, 0, sizeof(vram)); vram.Type = D3D12_HEAP_TYPE_DEFAULT;
      D3D12_RESOURCE_DESC td; memset(&td, 0, sizeof(td));
      td.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D; td.Width = 256; td.Height = 256; td.DepthOrArraySize = 1; td.MipLevels = 1;
      td.Format = DXGI_FORMAT_R8G8B8A8_UNORM; td.SampleDesc.Count = 1;
      ID3D12Resource* tex = nullptr; ID3D12Resource* idx = nullptr;
      HR(dev->CreateCommittedResource(&vram, D3D12_HEAP_FLAG_NONE, &td, D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&tex)));
      idx = make_buffer(&vram, D3D12_HEAP_FLAG_NONE, 16u << 20, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "idx");
      for (UINT i = 0; i < (256u * 256u * 4u) / 4u; i++) ((UINT32*)stagePtr)[i] = pattern(i, 7);
      for (UINT i = 0; i < (16u << 20) / 4; i++) ((UINT32*)stagePtr)[65536 + i] = (UINT)(pattern(i, 3) & 63u);
      D3D12_PLACED_SUBRESOURCE_FOOTPRINT pf; memset(&pf, 0, sizeof(pf));
      pf.Offset = 0; pf.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM; pf.Footprint.Width = 256; pf.Footprint.Height = 256; pf.Footprint.Depth = 1; pf.Footprint.RowPitch = 1024;
      D3D12_TEXTURE_COPY_LOCATION dst; memset(&dst, 0, sizeof(dst)); dst.pResource = tex; dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX; dst.SubresourceIndex = 0;
      D3D12_TEXTURE_COPY_LOCATION src; memset(&src, 0, sizeof(src)); src.pResource = stage; src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT; src.PlacedFootprint = pf;
      alloc->Reset(); list->Reset(alloc, nullptr);
      list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
      list->CopyBufferRegion(idx, 0, stage, 262144, 16u << 20);
      D3D12_RESOURCE_BARRIER bar; memset(&bar, 0, sizeof(bar));
      bar.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION; bar.Transition.pResource = tex; bar.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON; bar.Transition.StateAfter = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
      list->ResourceBarrier(1, &bar);
      list->Close(); ID3D12CommandList* ls[] = { list }; queue->ExecuteCommandLists(1, ls); gpu_wait();
      D3D12_SHADER_RESOURCE_VIEW_DESC svd; memset(&svd, 0, sizeof(svd));
      svd.Format = DXGI_FORMAT_R8G8B8A8_UNORM; svd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D; svd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
      svd.Texture2D.MipLevels = 1;
      D3D12_CPU_DESCRIPTOR_HANDLE c0 = dh->GetCPUDescriptorHandleForHeapStart();
      dev->CreateShaderResourceView(tex, &svd, c0);
      for (int k = 0; k < 64; k++) dev->CreateShaderResourceView(tex, &svd, at(c0, 1000 + k, inc));
      double best[2] = {1e300, 1e300};
      bool ok = true;
      for (int mode = 0; mode < 2; mode++) {
        for (int rep = 0; rep < 5; rep++) {
          alloc->Reset(); list->Reset(alloc, nullptr);
          list->SetDescriptorHeaps(1, &dh);
          list->SetComputeRootSignature(root);
          list->SetPipelineState(psoBindless);
          list->SetComputeRootShaderResourceView(0, idx->GetGPUVirtualAddress());
          list->SetComputeRootConstantBufferView(3, cbGpu);
          list->SetComputeRootUnorderedAccessView(4, outGpu);
          list->SetComputeRootDescriptorTable(5, dh->GetGPUDescriptorHandleForHeapStart());
          *(CBuf*)cbPtr = CBuf{16u << 20, 8192, (UINT)mode, 1000}; _mm_sfence();
          int slot = qslot++ % QSLOTS;
          list->EndQuery(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
          list->Dispatch(1, 1, 1);
          list->EndQuery(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
          list->ResolveQueryData(qheap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, qresult, (UINT64)slot * 16);
          list->Close();
          queue->ExecuteCommandLists(1, ls); gpu_wait();
          if (!out_word(0)) ok = false;
          uint64_t* q = nullptr; qresult->Map(0, nullptr, (void**)&q);
          double t = (double)(q[slot * 2 + 1] - q[slot * 2]) * 1e9 / (double)freq;
          qresult->Unmap(0, nullptr);
          if (t < best[mode]) best[mode] = t;
        }
      }
      printf("  static texture, the address depends on the previous result: %.0f ns per texel\n", best[0] / 8192.0);
      printf("  record index -> ResourceDescriptorHeap -> texel: %.0f ns per step (difference %+.0f ns)\n", best[1] / 8192.0, (best[1] - best[0]) / 8192.0);
      if (!ok) printf("  (the result is zero: the sanity check failed)\n");
      rel(idx); rel(tex); rel(dh);
    }
  }
  printf("\nmembench: done\n");
  return 0;
}
