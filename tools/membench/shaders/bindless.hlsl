// A texture by index from a record (SM 6.6, ResourceDescriptorHeap) against a static one.
// g_mode 0: static texture, the address depends on the previous result.
// g_mode 1: an index from a record buffer -> ResourceDescriptorHeap -> texel.
cbuffer C : register(b0, space0) { uint g_size; uint g_iters; uint g_mode; uint g_seed; };
ByteAddressBuffer g_idx : register(t0, space0);
Texture2D<float4> g_tex : register(t3, space0);
RWStructuredBuffer<uint4> g_out : register(u0, space0);
[numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
  if (id.x != 0) return;
  uint4 acc = uint4(1, 2, 3, 4);
  [loop]
  for (uint k = 0; k < g_iters; k++) {
    int2 p = int2((acc.x + k) & 255u, (acc.y * 7u + k) & 255u);
    if (g_mode == 0u) acc += g_tex.Load(int3(p, 0));
    else { uint i = g_idx.Load((acc.x + k) & (g_size - 4u)); Texture2D<float4> tex = ResourceDescriptorHeap[g_seed + (i & 63u)]; acc += tex.Load(int3(p, 0)); }
  }
  g_out[0] = acc;
}
