---
name: Wrong picture
about: Black patches, missing water, broken or missing effects
labels: picture
---

**What is visible**: where in the frame, when it appears, whether it recovers,
which scene and resolution.
**Screenshot**: optional — a description is enough; attach a screenshot if you are willing to share one.

## Log lines to attach

- The translation lines, with their `hash=` field:

  `shader translated ... names=[...]`
  `shader does not translate; its pipelines' draws are dropped`

- `refused-pipelines.txt` from the cache folder (`VICTORY_CACHE_DIR`), if any
  pipelines were refused — its lines say which program and why.
- The frame line of the same seconds (`N fps, X ms/frame ...`), so the
  difference can be tied to the dropped draws, if any.
