<div align="center">

# The ABI of per-draw constants

*Open numbers. Open lab notebook. No hype.*

<br>

[**Today**](#-what-exists-today) &ensp;·&ensp;
[**Option 1**](#-option-1-root-constants-setgraphicsroot32bitconstants--impossible) &ensp;·&ensp;
[**Option 2**](#-option-2-root-cbv--root-srv-promotion--possible-needs-the-translator) &ensp;·&ensp;
[**Condition**](#-the-exact-condition-for-promotion) &ensp;·&ensp;
[**Cache key**](#-cache-key-logic) &ensp;·&ensp;
[**PORT_CBV**](#-port_cbv--written-switched-off-then-rejected) &ensp;·&ensp;
[**In-game step**](#-the-step-that-was-checked-in-the-game) &ensp;·&ensp;
[**Tables**](#-why-tables-survive-anyway) &ensp;·&ensp;
[**Order**](#-the-order)

</div>

<br>

> [!NOTE]
> Source: the Russian note `abi-constants.md`, written 30 November 2026 (the
> 30 November measurements were added the same day). This file exists so the
> translator is not reworked without a reason: one option is already written and
> switched off, and one is impossible.

---

## ▍ What exists today

Draw constants live in a descriptor table; the record is
`View::Constant(address, size)` (`draw.rs:4915-4952`). Per draw:

1. the table is rebuilt in dynamic slots (`dynamic(n)` + `CopyDescriptors` +
   `keep`) — the `slotcopy` stage, **11.2 µs/draw**;
2. the bytes are copied into upload memory **at submission** (`Step::Fill` →
   `copy_mapped`, `host.rs:8329-8336`);
3. the shader reads them through a **heap handle** (`createHandleFromHeap`,
   `victory-shader/src/emit/shader.rs:522-569`, loads in `lower.rs:8113-8176`).

---

## ▍ Option 1: root constants (`SetGraphicsRoot32BitConstants`) — impossible

Root constants are stamped into the command stream **at record time**. The
contract here is to read the bytes **at submission**, and a test covers it:

```
draw.rs:6542  list … Close()
draw.rs:6544  a.0[0] = 0x12345678; b.0[0] = 0xabcdef01;   ← written AFTER Close
draw.rs:6546  host.execute_sync_internal(&list)
draw.rs:6551  the NEW value is expected
```

Root constants would deliver stale bytes. That is not slowness — it is a
different picture; the code already carries a warning about the same class of
mistake (records read before their writes produced disappearing palms,
`draw.rs:763-777`). Also: root constants are limited to 64 dwords, the title's
constants reach 64 KiB (`descriptor/host.rs:4385-4392`), and the root
signature budget is already occupied by `user_data` up to index 45
(`lower.rs:3384-3386`). **Do not do it.**

---

## ▍ Option 2: root CBV / root SRV promotion — possible, needs the translator

`SetGraphicsRootConstantBufferView` (`draw.rs:2491-2525`) fixes the **address**
at record time; the GPU reads the **data** at that address at execution. The
semantics hold: fill the upload slot at submission, as today. A root SRV goes
further: the shader reads raw bytes (`rawBufferLoad`) from a root SRV, which
needs only 4-byte alignment where a raw CBV needs 16.

What blocks it today: the title's cbuffer is declared in the shader as a heap
descriptor (`space0`, via handle), while a root binding is `b<slot> space1`
(`emit/shader.rs:394-416`). The change spans two crates:

| file | change | size |
|---|---|---|
| `emit/mod.rs` | a new root-binding kind in `UserData`/`HostShader` | ~20–40 lines |
| `emit/shader.rs` | declare the cbuffer as `b<slot> space1` for the promoted ones | ~20–40 |
| `emit/lower.rs` | cbuffer load site: `user_at()` / root handle instead of `createHandleFromHeap` | ~60–120 |
| `pipeline/host.rs` | a root CBV/SRV parameter for these constants, inside the 64-dword budget | ~20–40 |
| `draw.rs` | `bind`: root binding to the upload slot instead of writing into the table | ~80–150 |
| `emit/*` tests | expected `user_data_dwords`, handles | ~50–100 |

The hard part is agreement: the translator must know in advance that a cbuffer
becomes a root binding, while the host decides it in `tables_with_extents`.
The decision must be computed from the console root signature (both sides see
it), not from the state of a particular draw. One root binding carries one
parameter; a table carries many records. Total: 250–400 lines in two crates, a
pipeline-cache rebuild, medium risk. The prize: the whole `slotcopy` for
constant tables (up to 11 µs/draw).

---

## ▍ The exact condition for promotion

From the 30 November counters (`port_cbv::root_candidate`,
`CONST_PER_STAGE_*`, live run with `VICTORY_PORT_CBV=1`):

```
constant buffers a root SRV would carry (the ABI step):
  8,741 a frame, 4,723.8 KB
  7,687 of them (88 %) are not 16-byte aligned — a raw view is impossible

a stage's tables name 1.72 constant buffers on average, 17 at most (322,968 stages)
bound as root descriptors they would take 34 dwords of the root signature's 64
```

- **2.9 constants per draw** (8,741 / 3,000). At the measured 3.4 µs per slot
  (`slotcopy` 11.2 µs over 3.3 slots) promotion is expected to save **up to 10 µs/draw**,
  that is **up to 30 ms** at 3,000 draws, plus **4.6 MB of constant copies a
  frame** (the `defer_constants` and the 64 KiB scratch go with them).
- **88 % cannot be solved with a raw view** (16-byte alignment) — only a root
  SRV (4-byte alignment) works, which is exactly the ABI step.
- **Budget**: the average case (2 constants = 4 dwords) fits; the maximum
  (17 constants = 34 dwords) does not fit next to `user_data` up to 45 — so
  promotion must refuse by budget and leave the table. Promotion is decided
  from the console root signature; a load that goes through a descriptor
  (two leaves or a dynamic index) keeps the table and marks the key with the
  `TABLE_CBV_DESCRIPTOR` bit (bit 31 of the offset) so the host does not skip
  that descriptor.

---

## ▍ Cache-key logic

The promotion list travels with the shader through the pipeline cache:

1. `shader_cache.rs` `decode()` used to return an empty `table_cbv_srvs` while
   `cached()` still served the entry: DXIL read constants through a root SRV
   the host never bound, and wave64 crashed (wave62–64 numbers are invalid).
   The codec now carries the list at the tail of the record.
2. Entries of the old kind are treated as unreadable when the flag is on and
   are translated again — the flag effectively takes part in the cache key.
3. The `TABLE_CBV_DESCRIPTOR` bit on a promoted key forces the host to keep
   binding that descriptor.

---

## ▍ `PORT_CBV` — written, switched off, then rejected

`port_cbv.rs` reads constants as raw bytes straight from the title's memory:
a raw view starts at 16 bytes, a root SRV at 4, so the 256-byte alignment
requirement disappears and nothing is copied ("nothing is copied or done at
submission" — ~23,000 copies and ~9 MB a frame would go). The semantics are
closer to the console, not further: the GPU reads the bytes at draw execution
and sees what the title wrote after submission — as on the console. The
recorded assumption: "the title writes its constants into a ring it waits on
its fences for"; a fallback to a copy exists for constants that are not "in
place".

The live measurement rejected it: 0 tables read in place, 583 not in place,
**2,184 not on 16 bytes** — raw views cannot express them. The API answer is
the root SRV, which is option 2.

---

## ▍ The step that was checked in the game

`VICTORY_TABLE_CBV_SRV=1`, 66 frames, full scene: 0 crashes, 0 OOM (after the
fix: the constant copy takes exactly `size`, not to the end of the buffer),
0 bind warnings; 1–2k draws 17.7 fps, 2–3k 10.4, 3–6k 9.0. Alone it saves
little: constants are 8,741 per frame against 2,043,872 descriptors copied,
and `slotcopy` + `slotread` stay at 25.7 of 36.4 µs/draw. Promotion pays when
combined with dropping `has_cbv` for a fully promoted table (the title's table
is read in place; the constant binds from scratch, reads past `size` return 0)
and with content-keyed pooling of the template part — about 57 % of constant
tables repeat another table's non-constant content (see `journal.md`).

---

## ▍ Why tables survive anyway

Even with constants promoted, some tables remain: `needs_snapshot` demands a
fresh copy when a table slot lies **beyond the host heap** (`draw.rs:481-494`),
and on NVIDIA the host heap is capped at `PORTABLE_VIEWS = 1,000,000`
(`descriptor/host.rs:1452`) against the title's heap of "a little over
1,000,000 views" — a tier-2 driver limit, not a bug here (AMD tier 3 takes
2^21, `UNCAPPED_VIEWS`). Consequences:

- such tables (9,191 a frame) cannot be removed, only made cheaper;
- slots ≥1M read as null — part of the "missing" textures came from here;
- the real cure is a residency scheme (keep the views a frame needs inside the
  1M slots and swap them) — separate work.

---

## ▍ 4 December: the pointer model is already in the tree

The shader already computes the game slot and reads `heap[base + reg]` through
`createHandleFromHeap` (`lower.rs`, `shader.rs`), with the base in user data. What the tree lacks is
the **catalogue** for slots beyond the mirror: a u32 "game slot → host heap slot" map in a VRAM
buffer, read as a root SRV. That is a **cap/residency** mechanism, not an fps lever — with
`TABLE_SAME` a frame makes 246 fresh tables / 824 slots ≈ 1–2 ms, and the old
11.2 + 12.9 µs/draw figures predate `TABLE_SAME`. The catalogue is deferred; the next ABI step is
promotion with the 4 KiB constant tail (473 was a cold start, not a verdict). Root constants remain
impossible (the submit-byte contract).

## ▍ The order

1. `PORT_CBV=1` — measured, rejected (2,184 constants not 16-byte aligned).
2. Option 2 (root CBV / root SRV promotion), starting from `lower.rs` and
   `shader.rs`, step by step, with a measurement after each step; promotion
   refuses by budget.
3. Option 1 (root constants) — never: it breaks the contract covered by the
   test.

---

<div align="center">

*wine-city · measured, not promised*

</div>
