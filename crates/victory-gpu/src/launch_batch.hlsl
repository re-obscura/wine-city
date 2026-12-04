// The launch of a run of mesh records by the card (`launch.rs`,
// `VICTORY_MESH_BATCH=1`): an amplification shader of ours in front of a
// translated mesh shader, one group of it for each draw of the run.
//
// Group `g` reads the run's block `g`: the mesh shader's user data (the dwords
// the host would have set as root constants; the translated mesh shader reads
// them from the payload instead, `mesh_payload_bytes`) and what launches the
// draw: the three words of its record, at the record buffer's `block[64]`, or
// a count the CPU knows (`block[65]`). The user data is copied into the
// payload, which is what the mesh shader reads; the record is bounded and
// charged to the list's budget as the clamp of `indirect.rs` does it, and a
// record that does not fit whole runs empty.
//
// A run of one (a draw whose state changed, or a direct dispatch) is the same
// dispatch as before, with its block alone.
//
// Compiled with the Windows SDK's dxc (signed by its dxil.dll) and kept as
// bytes in `launch_batch_code.rs`, which says how.

// The mesh shader's user data: as many dwords as a root signature holds, so
// any index a translated mesh shader reads is here (`shader.rs`
// `PAYLOAD_DWORDS`).
struct Payload {
    uint d[64];
};
groupshared Payload payload;

// `count`: the draws of the run, one a group. `block`: the bytes from one
// draw's block to the next. `base`: the run's first block (draw `g` of it is
// block `base + g`, and a run never spans two chunks of blocks).
cbuffer Launch : register(b0, space9) {
    uint count;
    uint block;
    uint base;
};
// The records of the run (`block[64]` is the record's byte offset here).
ByteAddressBuffer record : register(t0, space9);
// The blocks: `block[0..64)` the mesh shader's user data, `block[64]` the
// record's offset, `block[65]` the group count of a draw the CPU knows (all
// ones: a record).
ByteAddressBuffer blocks : register(t1, space9);
// The list's work so far in its first word; the largest group count a
// record asked for and the groups asked in all in the next two.
RWByteAddressBuffer budget : register(u0, space9);

static const uint BUDGET = 1u << 27;
static const uint DIRECT_NONE = 0xffffffffu;
static const uint AT_RECORD = 64u;
static const uint AT_COUNT = 65u;

[numthreads(1, 1, 1)]
void main(uint3 group : SV_GroupID) {
    uint at = (base + group.x) * block;
    [unroll]
    for (uint k = 0; k < 64; k += 1) {
        payload.d[k] = blocks.Load(at + k * 4u);
    }
    uint3 g = uint3(0, 0, 0);
    uint direct = blocks.Load(at + AT_COUNT * 4u);
    if (direct != DIRECT_NONE) {
        // Known on the CPU, as before: no budget, the host's limit only.
        g = uint3(min(direct, 65535u), 1u, 1u);
    } else {
        uint3 asked = record.Load3(blocks.Load(at + AT_RECORD * 4u));
        // A record over the most a dispatch runs is a slot the title has not
        // filled (it leaves all ones there): it runs no groups at all, as
        // the clamp of `indirect.rs` leaves it.
        bool real = asked.x <= 65535u;
        g = real ? uint3(min(asked.x, 65535u), min(asked.y, 1u), min(asked.z, 1u)) : uint3(0, 0, 0);
        uint cost = g.x * g.y * g.z * 128u;
        // As the clamp charges one record: a record that does not fit whole
        // runs empty and takes the rest of the budget.
        bool fit = true;
        if (cost > 0) {
            uint before;
            budget.InterlockedOr(0, 0, before);
            fit = false;
            [allow_uav_condition]
            while (before < BUDGET) {
                uint next = (BUDGET - before <= cost) ? BUDGET : (before + cost);
                uint prev;
                budget.InterlockedCompareExchange(0, before, next, prev);
                if (prev == before) {
                    fit = BUDGET - before >= cost;
                    break;
                }
                before = prev;
            }
        }
        if (!fit) {
            g = uint3(0, 0, 0);
        }
        uint was;
        budget.InterlockedMax(4, asked.x, was);
        budget.InterlockedAdd(8, min(asked.x, 1u << 24), was);
    }
    DispatchMesh(g.x, g.y, g.z, payload);
}
