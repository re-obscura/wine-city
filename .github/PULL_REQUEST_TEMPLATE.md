## What changed

## Checklist

- [ ] Before/after numbers from one scene, one run each (scene, draws a frame,
      resolution, layer — Proton/vkd3d or Windows — named).
- [ ] A new flag: its name is part of the shader cache key, so a cache built
      before the change keeps working.
- [ ] Without the flag the behaviour is the same as before.
- [ ] No new failures (`cargo test --workspace --locked` has six known ones on
      the reference machine; for the Proton side, `scripts/dev/wtest.sh
      <worktree> <package>`).
- [ ] `docs/lab/` or `docs/benchmarks.md` updated with the measurement (or a
      line saying why there is none).
