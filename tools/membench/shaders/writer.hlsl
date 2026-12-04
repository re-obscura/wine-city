// The GPU writes into a buffer; the CPU watches for when it sees it.
cbuffer C : register(b0, space0) { uint g_size; uint g_iters; uint g_mode; uint g_seed; };
RWByteAddressBuffer g_out : register(u0, space0);
[numthreads(1,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
  [loop]
  for (uint k = 0; k < 256; k++) g_out.Store(k * 4, g_seed + k);
  g_out.Store(1024, g_seed);
}
