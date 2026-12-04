// Read bandwidth: 16k threads read a buffer in uint4s.
cbuffer C : register(b0, space0) { uint g_size; uint g_iters; uint g_mode; uint g_seed; };
ByteAddressBuffer g_data : register(t0, space0);
RWStructuredBuffer<uint4> g_out : register(u0, space0);
[numthreads(256,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
  if (g_mode == 1u) {
    // One checksum by one thread: the GPU must have read everything the CPU wrote.
    if (id.x != 0) return;
    uint acc = 0;
    [loop]
    for (uint k = 0; k < g_size / 4u; k++) acc += g_data.Load(k * 4u) * (k + 1u);
    g_out[0] = uint4(acc, 0, 0, 0);
    return;
  }
  uint n = g_size / 16;
  uint stride = 256u * 64u;
  uint count = max(1u, (n * g_iters) / stride);
  uint4 acc = uint4(0, 0, 0, 0);
  [loop]
  for (uint k = 0; k < count; k++) {
    uint i = k * stride + id.x;
    uint4 v = g_data.Load4((i % n) * 16);
    acc.x += v.x ^ v.y; acc.y += v.z ^ v.w; acc.z += v.x + v.w; acc.w += v.y * 3u + v.z;
  }
  g_out[id.x % 256u] = acc;
}
