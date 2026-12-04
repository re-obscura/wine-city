// The "descriptors read by a shader" model: record -> catalog -> data (3 dependent loads).
// g_mode: 0 — the record only; 1 — record + catalog; 2 — all three.
cbuffer C : register(b0, space0) { uint g_size; uint g_iters; uint g_mode; uint g_seed; };
ByteAddressBuffer g_records : register(t0, space0);
ByteAddressBuffer g_dir : register(t1, space0);
ByteAddressBuffer g_data : register(t2, space0);
RWStructuredBuffer<uint4> g_out : register(u0, space0);
[numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
  if (id.x != 0) return;
  uint acc = 0; uint rec = 0;
  [loop]
  for (uint k = 0; k < g_iters; k++) {
    rec = g_records.Load((k * 16384u) & (g_size - 4u));
    if (g_mode == 0u) { acc += rec; }
    else { uint d = g_dir.Load(rec); if (g_mode == 1u) acc += d; else acc += g_data.Load(d + ((k & 63u) << 2)); }
  }
  g_out[0] = uint4(acc, rec, 0, 0);
}
