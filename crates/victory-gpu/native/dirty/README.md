# dirty — the native dirty-page helper

The ELF `.so` that answers `victory-gpu`'s dirty-page askings without
`GetWriteWatch` under Wine. Design and numbers: `REPORT.md` in the session
directory; the protocol is `dirty_proto.h`.

## Build

```bash
./build.sh            # gcc -O2 -shared -fPIC -pthread -> libvictory_dirty.so
```

## Run

The helper must be preloaded into the process the layer runs in; Proton passes
`LD_PRELOAD` to every process it starts, and the helper answers only the one
whose cookie address the request names (the layer's own process).

```bash
SHM=/dev/shm/victory-dirty-$$
LD_PRELOAD=$PWD/crates/victory-gpu/native/dirty/libvictory_dirty.so \
VICTORY_DIRTY_SCAN=1 VICTORY_DIRTY_SHM=$SHM \
  <the game, as usual>
```

`VICTORY_DIRTY_SCAN=1` alone is not enough: without the preload there is no
helper, the layer logs one line and keeps `GetWriteWatch`. Without the switch
the layer takes its old path byte for byte.

The shm file is created and sized by the helper at process start (about 4.5
MB, one per launch path). A second launch must use another path.

## What it does

* Registers private writable VMAs of the requested ranges in a userfaultfd
  with `MODE_WP` and `UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED`.
* Answers a request with one `PAGEMAP_SCAN(PM_SCAN_WP_MATCHING |
  PM_SCAN_CHECK_WPASYNC)` per registered piece: the scan reports the written
  4 KiB pages and re-arms them, no `UFFDIO_WRITEPROTECT` pass.
* Answers a piece it has just registered whole (a scan cannot tell its old
  writes from new); later requests are exact.
* Refuses a request naming `MAP_SHARED` memory (view memory: the pages are
  aliased, and the layer tracks them with its own guards), and any scan
  failure; the layer then asks `GetWriteWatch` as before.
* Reads `/proc/self/maps` only through `PROCMAP_QUERY`, one VMA at a time,
  and only for the parts no registration covers.

No root, no ptrace, no remote scan.
