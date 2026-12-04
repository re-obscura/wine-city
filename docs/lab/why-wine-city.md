<div align="center">

# Why wine-city, and not an existing fork

*Open numbers. Open lab notebook. No hype.*

<br>

[**Upstreams**](#-what-each-upstream-actually-has) &ensp;·&ensp;
[**foxhound**](#-why-not-take-foxhound-whole) &ensp;·&ensp;
[**Hydra**](#-why-not-take-hydra-whole) &ensp;·&ensp;
[**"Not useless"**](#-what-not-useless-means-concretely)

</div>

<br>

> [!NOTE]
> Source: the Russian note `why-this-fork.md`, 29 November 2026, adapted to the
> wine-city name and its Linux-first positioning.

---

Short answer: no upstream has all of it. The layer here is the only tree that
combines a Linux port, an amplification-stage mesh launch, the folded wave64
form, and the small-card fixes measured on 6 GB — and it is Linux-first: every
number in `docs/lab/` was produced under Linux/Proton on one machine, and the
repository reports Linux only.

---

## ▍ What each upstream actually has

Checked 29 November 2026, by file:

| mechanism | foxhound | Neo | NVIDIA | Hydra | Vice-Tay | wine-city |
|---|---|---|---|---|---|---|
| `launch.rs` — mesh launch | — | — | — | **yes** | — | **yes** (from Hydra, + our 0-group guard) |
| `fold.rs` — folded wave64 | — | **yes** | **yes** | — | — | **yes** (from Neo) |
| paired wave64 | yes | yes | yes | yes | **yes** | yes (from Vice-Tay) |
| Linux / Proton docs | — | yes | yes | — | — | **yes, plus measured Linux numbers** |
| `TEXTURES_IN_PC`, `ROOM_REAL`, PR #36 | **yes** | — | — | — | — | being ported |
| `PLANE_SAME`, `FAULT_ASK`, `PLANE_PIN` | **yes** | — | — | — | — | ported / in progress |
| 6 GB measurements | one line | yes | yes | — | yes | **this machine** |

So the work is not a duplicate of any one fork: it is an assembly, and each
piece has been measured by whoever wrote it first. What is ours alone is the
order in which they are combined on a 6 GB card under Proton, and the numbers
that come out — on 30 November the same scene, camera, machine and profile gave
this build 10.7 fps against 4.0 for the upstream cool_fox release in frames of
4 500–5 300 draws (waves 80/81).

---

## ▍ Why not take foxhound whole

1. It is Windows-first: launcher `.cmd`, `Update-VIctory.cmd`, tasks for the
   Windows scheduler. Under Proton that machinery is dead weight, and its
   release build ignores scripted input, which made a scripted comparison
   impossible (see `journal.md`, wave75).
2. It has no `launch.rs`: the amplification-stage draw is one of the two
   largest measured wins here (16.8 → 7.5 µs a draw), and it is Hydra's.
3. It has no `fold.rs`: the shadow mask and hair programs stay approximate.
4. Its memory work is measured on 12 and 8 GB cards; ours is the 6 GB case,
   with a 4,864 MB planned budget and BAR1 of 256 MB.

---

## ▍ Why not take Hydra whole

Hydra is the base here, and it has the mesh launch and the Linux port. It does
not have the folded form, the small-card residency work, or the
submitting-thread fixes from foxhound. That is exactly what this tree adds.

---

## ▍ What "not useless" means, concretely

Every port in this tree either came with a measured number from its author, or
was measured here before and after. Two of our own beliefs were refuted by
measurement and are written down in `measurements.md`: that the GPU was the
wall, and that the textures were being uploaded. Both were wrong in the same
direction — the layer was doing work it did not need to.

> [!TIP]
> **The rule for further work:** if a change has no before/after number on a
> dense scene, it does not go in.

---

<div align="center">

*wine-city · measured, not promised*

</div>
