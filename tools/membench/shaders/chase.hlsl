// Dependent-read latency: one thread walks a chain of pointers.
cbuffer C : register(b0, space0) { uint g_size; uint g_iters; uint g_mode; uint g_seed; };
ByteAddressBuffer g_data : register(t0, space0);
RWStructuredBuffer<uint4> g_out : register(u0, space0);
[numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
  if (id.x != 0) return;
  uint i = 0; uint acc = 0;
  [loop]
  for (uint k = 0; k < g_iters; k++) { i = g_data.Load(i); acc += i; }
  g_out[0] = uint4(acc, i, 0, 0);
}
