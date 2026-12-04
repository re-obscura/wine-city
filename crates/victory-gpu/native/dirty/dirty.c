/* The native dirty-page helper: an LD_PRELOAD .so with one thread inside the
 * game's process. It owns a userfaultfd write-protect context (only the
 * process that maps the memory can register its own mm) and answers the PE
 * layer's scan requests through the ring in dirty_proto.h.
 *
 * Why: GetWriteWatch under Wine walks the title's memory through one
 * virtual_mutex for all of it; six submitting threads queue on it and a frame
 * spends 24.8-25.0 ms there (10.8 ms on the frame's own thread; the dirtybit
 * bench, wave 366). uffd-WP async plus one PAGEMAP_SCAN(PM_SCAN_WP_MATCHING)
 * over the committed ranges gives the same page list in a few milliseconds,
 * does not grow with map/unmap churn, and its re-arm is inside the scan
 * (UFFDIO_WRITEPROTECT over a GiB costs 15.7 ms, not done here).
 *
 * What is registered: private writable VMAs only, and only the parts the
 * layer names. Writable MAP_SHARED memory is view memory: its pages are
 * aliased, a write through another view does not set this view's dirty bit,
 * and the layer tracks it with its own guards. A request naming any of it is
 * answered unsupported, and the layer asks GetWriteWatch as before.
 *
 * How a request is answered, without reading /proc/self/maps: for each named
 * range, the parts already covered by a registration are scanned with
 * PAGEMAP_SCAN(PM_SCAN_WP_MATCHING | PM_SCAN_CHECK_WPASYNC), which also
 * re-arms them; the uncovered parts are looked up one VMA at a time with
 * PROCMAP_QUERY. A private writable VMA there is registered (UFFDIO_REGISTER,
 * MODE_WP), primed with a scan, and answered whole for this request (a scan
 * cannot tell its old writes from new ones). CHECK_WPASYNC makes a
 * registration lost under us (a MAP_FIXED replacement, a decommit) an error
 * instead of silence; a private piece that lost it is answered whole and
 * registered again by the next request, a shared one makes the whole request
 * unsupported. Nothing here needs root.
 *
 * A scan that stops before the end of its piece (the region vector full) is
 * continued from walk_end; an answer that does not fit VD_MAX_PAGES, or a
 * whole-range list that does not fit VD_MAX_ALL, sets overflow and the layer
 * takes the request's ranges whole — a copy too many, never one too few.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/inotify.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>
#include <linux/fs.h>
#include <linux/userfaultfd.h>

#include "dirty_proto.h"

#ifdef VD_DEBUG
#define DBG(...) do { fprintf(stderr, "vd: " __VA_ARGS__); fprintf(stderr, "\n"); } while (0)
#else
#define DBG(...) do { } while (0)
#endif

#define VECN 8192u
#define MAX_PIECES 16384u
#define SPIN_US 500.0

enum { PIECE_GAP = 0, PIECE_REG = 1, PIECE_UNWATCHED = 2 };

struct piece {
    uint64_t s, e;
    uint32_t kind;
};

/* Registered [s, e) segments, sorted, adjacent ones merged. `watched` 0: the
 * kernel would not register it; every request answers it whole. */
struct reg {
    uint64_t s, e;
    uint32_t watched;
};
static struct reg *regs;
static size_t nreg, capreg;

static struct piece *pieces;
static size_t npieces;

static uint8_t *base;
static uint32_t *h32;
static uint64_t *h64;
static int uffd = -1, pmfd = -1, mapsfd = -1;
static struct page_region *vec;
static uint32_t cur_slot;
static uint32_t answer_pages, answer_all;
static int answer_overflow;

static double now_ms(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec * 1e3 + (double)ts.tv_nsec / 1e6;
}

static uint32_t load32(unsigned off)
{
    return __atomic_load_n(&h32[off / 4], __ATOMIC_ACQUIRE);
}

static void store32(unsigned off, uint32_t v)
{
    __atomic_store_n(&h32[off / 4], v, __ATOMIC_RELEASE);
}

static void add64(unsigned off, uint64_t v)
{
    __atomic_add_fetch(&h64[off / 8], v, __ATOMIC_RELAXED);
}

/* ------------------------------------------------------------ the mapping */

static uint8_t *slot_base(uint32_t i)
{
    return base + VD_BUF_OFF + (size_t)i * VD_SLOT_BUF_BYTES;
}

static struct vd_range *slot_ranges(uint32_t i)
{
    return (struct vd_range *)slot_base(i);
}

static uint64_t *slot_pages(uint32_t i)
{
    return (uint64_t *)(slot_base(i) + VD_MAX_RANGES * VD_RANGE_BYTES);
}

static struct vd_list *slot_all(uint32_t i)
{
    return (struct vd_list *)(slot_base(i) + VD_MAX_RANGES * VD_RANGE_BYTES + VD_MAX_PAGES * 8u);
}

static uint32_t *slot32(uint32_t i, unsigned off)
{
    return (uint32_t *)(base + VD_SLOTS_OFF + (size_t)i * VD_SLOT_BYTES + off);
}

static uint64_t *slot64(uint32_t i, unsigned off)
{
    return (uint64_t *)(base + VD_SLOTS_OFF + (size_t)i * VD_SLOT_BYTES + off);
}

static uint32_t slot_state(uint32_t i)
{
    return __atomic_load_n(slot32(i, VD_S_STATE), __ATOMIC_ACQUIRE);
}

static void slot_store(uint32_t i, unsigned off, uint32_t v)
{
    __atomic_store_n(slot32(i, off), v, __ATOMIC_RELEASE);
}

/* ------------------------------------------------------------- userfault */

static int uffd_open(void)
{
    uffd = (int)syscall(SYS_userfaultfd, O_CLOEXEC | O_NONBLOCK | UFFD_USER_MODE_ONLY);
    if (uffd < 0)
        return -errno;
    struct uffdio_api api;
    memset(&api, 0, sizeof api);
    api.api = UFFD_API;
    api.features = UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED;
    if (ioctl(uffd, UFFDIO_API, &api) < 0)
        return -errno;
    pmfd = open("/proc/self/pagemap", O_RDONLY | O_CLOEXEC);
    if (pmfd < 0)
        return -errno;
    mapsfd = open("/proc/self/maps", O_RDONLY | O_CLOEXEC);
    if (mapsfd < 0)
        return -errno;
    vec = calloc(VECN, sizeof *vec);
    pieces = malloc(MAX_PIECES * sizeof *pieces);
    return vec && pieces ? 0 : -ENOMEM;
}

static int register_one(uint64_t s, uint64_t e)
{
    struct uffdio_register r;
    memset(&r, 0, sizeof r);
    r.range.start = s;
    r.range.len = e - s;
    r.mode = UFFDIO_REGISTER_MODE_WP;
    if (ioctl(uffd, UFFDIO_REGISTER, &r) < 0)
        return -errno;
    return 0;
}

/* ---------------------------------------------------------- reg bookkeeping */

static size_t reg_find(uint64_t s)
{
    size_t lo = 0, hi = nreg;
    while (lo < hi) {
        size_t mid = (lo + hi) / 2;
        if (regs[mid].e <= s)
            lo = mid + 1;
        else
            hi = mid;
    }
    return lo;
}

static int reg_covers(uint64_t s, uint64_t e)
{
    size_t i = reg_find(s);
    return i < nreg && regs[i].s <= s && regs[i].e >= e;
}

static void reg_add(uint64_t s, uint64_t e, uint32_t watched)
{
    if (e <= s || reg_covers(s, e))
        return;
    if (nreg == capreg) {
        size_t cap = capreg ? capreg * 2 : 256;
        struct reg *r = realloc(regs, cap * sizeof *regs);
        if (!r)
            return;
        regs = r;
        capreg = cap;
    }
    size_t at = reg_find(s);
    memmove(&regs[at + 1], &regs[at], (nreg - at) * sizeof *regs);
    regs[at].s = s;
    regs[at].e = e;
    regs[at].watched = watched;
    nreg++;
    for (size_t i = 1; i < nreg;) {
        if (regs[i - 1].e >= regs[i].s) {
            if (regs[i].e > regs[i - 1].e)
                regs[i - 1].e = regs[i].e;
            if (!regs[i].watched)
                regs[i - 1].watched = 0;
            memmove(&regs[i], &regs[i + 1], (nreg - i - 1) * sizeof *regs);
            nreg--;
        } else {
            i++;
        }
    }
}

static void reg_remove(uint64_t s, uint64_t e)
{
    size_t w = 0;
    for (size_t i = 0; i < nreg; i++) {
        struct reg r = regs[i];
        if (r.e <= s || r.s >= e) {
            regs[w++] = r;
            continue;
        }
        if (r.s < s) {
            regs[w].s = r.s;
            regs[w].e = s;
            regs[w].watched = r.watched;
            w++;
        }
        if (r.e > e) {
            regs[w].s = e;
            regs[w].e = r.e;
            regs[w].watched = r.watched;
            w++;
        }
    }
    nreg = w;
}

/* ------------------------------------------------------------------- scan */

static int add_all(uint64_t s, uint64_t e)
{
    if (e <= s)
        return 0;
    if (answer_all >= VD_MAX_ALL) {
        answer_overflow = 1;
        return -1;
    }
    struct vd_list *all = slot_all(cur_slot);
    all[answer_all].start = s;
    all[answer_all].len = e - s;
    answer_all++;
    return 0;
}

static int add_piece_pages(uint64_t s, uint64_t e)
{
    uint64_t *pages = slot_pages(cur_slot);
    for (uint64_t p = s; p < e; p += 4096) {
        if (answer_pages >= VD_MAX_PAGES) {
            answer_overflow = 1;
            return -1;
        }
        pages[answer_pages++] = p >> 12;
    }
    return 0;
}

/* One PAGEMAP_SCAN over the registered piece [s, e); `collect`: append the
 * written pages. Returns 0, the count is capped (overflow), or a negative
 * errno (EPERM: a page is not WP-enabled any more). */
static int scan_piece(uint64_t s, uint64_t e, int collect)
{
    uint64_t pos = s;
    while (pos < e) {
        struct pm_scan_arg a;
        memset(&a, 0, sizeof a);
        a.size = sizeof a;
        a.flags = PM_SCAN_WP_MATCHING | PM_SCAN_CHECK_WPASYNC;
        a.start = pos;
        a.end = e;
        a.vec = (uint64_t)(uintptr_t)vec;
        a.vec_len = VECN;
        a.category_mask = PAGE_IS_WRITTEN;
        a.return_mask = PAGE_IS_WRITTEN;
        long ret = ioctl(pmfd, PAGEMAP_SCAN, &a);
        if (ret < 0)
            return -errno;
        if (collect) {
            for (long k = 0; k < ret; k++)
                if (add_piece_pages(vec[k].start, vec[k].end) < 0)
                    return 0;
        }
        if (a.walk_end <= pos)
            return 0; /* no progress and no error: done with what it saw */
        pos = a.walk_end;
    }
    return 0;
}

/* ------------------------------------------------------------------ VMA query */

struct vma {
    uint64_t s, e, flags;
};

static int procmap(uint64_t at, struct vma *out)
{
    struct procmap_query q;
    memset(&q, 0, sizeof q);
    q.size = sizeof q;
    q.query_flags = PROCMAP_QUERY_COVERING_OR_NEXT_VMA;
    q.query_addr = at;
    if (ioctl(mapsfd, PROCMAP_QUERY, &q) < 0)
        return -errno;
    out->s = q.vma_start;
    out->e = q.vma_end;
    out->flags = q.vma_flags;
    return 0;
}

/* Adds the private writable pieces of the gap [s, e) to `pieces`; returns
 * -1 if a shared writable VMA is there (the request is not ours to answer),
 * -2 if `pieces` is full. */
static int gap_pieces(uint64_t s, uint64_t e)
{
    uint64_t at = s;
    while (at < e) {
        struct vma v;
        int rc = procmap(at, &v);
        if (rc < 0)
            return 0; /* nothing mapped at or after `at` */
        if (v.s >= e || v.e <= at)
            return 0;
        uint64_t a = v.s > at ? v.s : at;
        uint64_t b = v.e < e ? v.e : e;
        if (a < b) {
            if ((v.flags & PROCMAP_QUERY_VMA_SHARED) && !(v.flags & PROCMAP_QUERY_VMA_WRITABLE))
                return -1; /* view memory: aliased pages, not ours */
            if (v.flags & PROCMAP_QUERY_VMA_WRITABLE) {
                if (v.flags & PROCMAP_QUERY_VMA_SHARED)
                    return -1;
                if (npieces >= MAX_PIECES)
                    return -2;
                pieces[npieces].s = a;
                pieces[npieces].e = b;
                pieces[npieces].kind = PIECE_GAP;
                npieces++;
            }
        }
        at = v.e;
    }
    return 0;
}

/* Splits one named range into the parts already registered (PIECE_REG /
 * PIECE_UNWATCHED) and the gaps after them (PIECE_GAP). */
static int range_pieces(uint64_t s, uint64_t e)
{
    uint64_t at = s;
    size_t i = reg_find(s);
    while (i < nreg && regs[i].s < e) {
        uint64_t a = regs[i].s > s ? regs[i].s : s;
        uint64_t b = regs[i].e < e ? regs[i].e : e;
        if (a > at) {
            int rc = gap_pieces(at, a);
            if (rc)
                return rc;
        }
        if (a < b) {
            if (npieces >= MAX_PIECES)
                return -2;
            pieces[npieces].s = a;
            pieces[npieces].e = b;
            pieces[npieces].kind = regs[i].watched ? PIECE_REG : PIECE_UNWATCHED;
            npieces++;
        }
        if (regs[i].e > at)
            at = regs[i].e;
        i++;
    }
    if (at < e)
        return gap_pieces(at, e);
    return 0;
}

/* Whether any MAP_SHARED VMA covers [s, e): a page lost its registration and
 * the address may be a view now. Shared memory is never ours, writable or
 * not: its pages are aliased. */
static int shared_over(uint64_t s, uint64_t e)
{
    uint64_t at = s;
    while (at < e) {
        struct vma v;
        if (procmap(at, &v) < 0)
            return 0;
        if (v.s >= e || v.e <= at)
            return 0;
        if (v.flags & PROCMAP_QUERY_VMA_SHARED)
            return 1;
        at = v.e;
    }
    return 0;
}

/* --------------------------------------------------------------- request */

static int process(uint32_t slot)
{
    struct vd_range *ranges = slot_ranges(slot);
    uint32_t n = __atomic_load_n(slot32(slot, VD_S_N_RANGES), __ATOMIC_ACQUIRE);
    if (n > VD_MAX_RANGES)
        n = VD_MAX_RANGES;
    npieces = 0;
    answer_pages = answer_all = 0;
    answer_overflow = 0;
    cur_slot = slot;

    /* Ownership: only the process the layer runs in may answer — the
     * cookie address holds the layer's value there and nowhere else. Every
     * request checks it: a helper of another Proton process must not read
     * its own empty maps and answer "nothing written". */
    {
        uint32_t owner = __atomic_load_n(&h32[VD_O_OWNER_PID / 4], __ATOMIC_ACQUIRE);
        if (owner != 0 && owner != (uint32_t)getpid())
            return -2;
        if (owner == 0) {
            uint64_t addr = __atomic_load_n(slot64(slot, VD_S_COOKIE_ADDR), __ATOMIC_ACQUIRE);
            uint64_t want = __atomic_load_n(slot64(slot, VD_S_COOKIE), __ATOMIC_ACQUIRE);
            if (addr == 0)
                return -2;
            int fd = open("/proc/self/mem", O_RDONLY | O_CLOEXEC);
            if (fd < 0)
                return -2;
            uint64_t got = 0;
            ssize_t rn = pread(fd, &got, sizeof got, (off_t)addr);
            close(fd);
            DBG("cookie addr %llx want %llx got %llx rn %zd pid %d", (unsigned long long)addr,
                (unsigned long long)want, (unsigned long long)got, rn, (int)getpid());
            if (rn != (ssize_t)sizeof got || got != want)
                return -2; /* not this process; stop for good */
            uint32_t zero = 0;
            if (!__atomic_compare_exchange_n(&h32[VD_O_OWNER_PID / 4], &zero, (uint32_t)getpid(), 0,
                                             __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE))
                return -2; /* another process claimed it */
        }
    }

    for (uint32_t i = 0; i < n; i++) {
        uint64_t s = ranges[i].start & ~4095ull;
        uint64_t end = ranges[i].start + ranges[i].len;
        if (end < ranges[i].start)
            continue;
        uint64_t e = (end + 4095ull) & ~4095ull;
        if (s >= e)
            continue;
        int rc = range_pieces(s, e);
        if (rc == -1) {
            __atomic_add_fetch(&h64[VD_O_UNSUPPORTED / 8], 1, __ATOMIC_RELAXED);
            store32(VD_O_ERR, 0);
            return -1;
        }
        if (rc == -2) {
            answer_overflow = 1;
            goto out;
        }
    }

    for (size_t i = 0; i < npieces; i++) {
        if (answer_overflow)
            goto out;
        struct piece p = pieces[i];
        if (p.kind == PIECE_UNWATCHED) {
            add_all(p.s, p.e);
            continue;
        }
        if (p.kind == PIECE_GAP) {
            int rc = register_one(p.s, p.e);
            if (rc < 0) {
                reg_add(p.s, p.e, 0);
                add_all(p.s, p.e);
                continue;
            }
            reg_add(p.s, p.e, 1);
            add_all(p.s, p.e);
            (void)scan_piece(p.s, p.e, 0);
            continue;
        }
        int rc = scan_piece(p.s, p.e, 1);
        if (rc == 0)
            continue;
        if (rc == -EPERM || rc == -ENOENT || rc == -EINVAL) {
            if (shared_over(p.s, p.e)) {
                __atomic_add_fetch(&h64[VD_O_UNSUPPORTED / 8], 1, __ATOMIC_RELAXED);
                store32(VD_O_ERR, 0);
                return -1;
            }
            /* Registration lost (a private map replaced it): answered whole
             * now, and the next request registers it afresh. */
            add_all(p.s, p.e);
            reg_remove(p.s, p.e);
            continue;
        }
        /* Any other scan failure: the layer's old path answers. */
        store32(VD_O_ERR, (uint32_t)(-rc));
        return -1;
    }

out:
    if (answer_overflow) {
        /* The whole request is answered whole; the page list is dropped. */
        answer_pages = 0;
        answer_all = 0;
        for (uint32_t i = 0; i < n; i++) {
            struct vd_range *r = &ranges[i];
            add_all(r->start & ~4095ull, (r->start + r->len + 4095ull) & ~4095ull);
        }
        __atomic_add_fetch(&h64[VD_O_OVERFLOWS / 8], 1, __ATOMIC_RELAXED);
    }
    return 0;
}

/* ------------------------------------------------------------- collector */

static int attach(void)
{
    const char *p = getenv("VICTORY_DIRTY_SHM");
    if (!p || !*p)
        return -1;
    for (int i = 0; i < 400; i++) {
        int fd = open(p, O_CREAT | O_RDWR | O_CLOEXEC, 0600);
        if (fd >= 0) {
            if (ftruncate(fd, (off_t)VD_FILE_BYTES) == 0) {
                void *m = mmap(NULL, VD_FILE_BYTES, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
                close(fd);
                if (m != MAP_FAILED) {
                    base = m;
                    return 0;
                }
                return -errno;
            }
            close(fd);
        }
        usleep(1000);
    }
    return -1;
}

static int bell_open(void)
{
    const char *p = getenv("VICTORY_DIRTY_SHM");
    char bell[4096];
    if (!p || strlen(p) + 6 >= sizeof bell)
        return -1;
    snprintf(bell, sizeof bell, "%s.bell", p);
    int fd = open(bell, O_CREAT | O_RDWR | O_CLOEXEC, 0600);
    if (fd < 0)
        return -1;
    int ifd = inotify_init1(IN_CLOEXEC | IN_NONBLOCK);
    if (ifd < 0) {
        close(fd);
        return -1;
    }
    if (inotify_add_watch(ifd, bell, IN_MODIFY) < 0) {
        close(ifd);
        close(fd);
        return -1;
    }
    close(fd);
    return ifd;
}

static int next_posted(void)
{
    int best = -1;
    uint64_t best_seq = 0;
    for (uint32_t i = 0; i < VD_SLOTS; i++) {
        if (slot_state(i) != VD_S_POSTED)
            continue;
        uint64_t seq = __atomic_load_n(slot64(i, VD_S_SEQ), __ATOMIC_ACQUIRE);
        if (best < 0 || seq < best_seq) {
            best = (int)i;
            best_seq = seq;
        }
    }
    return best;
}

/* Claims a posted slot: POSTED -> PROCESSING, one winner among the helpers
 * LD_PRELOAD put into every Proton process. */
static int claim(uint32_t i)
{
    uint32_t want = VD_S_POSTED;
    return __atomic_compare_exchange_n(slot32(i, VD_S_STATE), &want, VD_S_PROCESSING, 0,
                                       __ATOMIC_ACQ_REL, __ATOMIC_ACQUIRE);
}

static void drain_bell(int ifd)
{
    char buf[4096];
    while (read(ifd, buf, sizeof buf) > 0) {
    }
}

static void header_reset(void)
{
    memset(base, 0, VD_HEADER_BYTES);
    store32(VD_O_SLOTS, VD_SLOTS);
    store32(VD_O_MAX_RANGES, VD_MAX_RANGES);
    store32(VD_O_MAX_PAGES, VD_MAX_PAGES);
    store32(VD_O_HELPER_PID, (uint32_t)getpid());
    store32(VD_O_VERSION, VD_VERSION);
    store32(VD_O_MAGIC, VD_MAGIC);
}

/* A file left by a dead helper (the previous launch on the same path) is
 * started over; a live one is somebody else's and is left alone. */
static void reset_if_stale(void)
{
    uint32_t hp = load32(VD_O_HELPER_PID);
    if (load32(VD_O_MAGIC) != VD_MAGIC || load32(VD_O_VERSION) != VD_VERSION) {
        header_reset();
        return;
    }
    if (hp != 0 && hp != (uint32_t)getpid()) {
        if (kill((pid_t)hp, 0) < 0 && errno == ESRCH) {
            header_reset();
            return;
        }
        /* A helper of another process of this launch: the header (and the
         * owner) is shared, and this thread joins the ring as it is. */
        return;
    }
    if (hp == (uint32_t)getpid())
        return;
    header_reset();
}

static void *collector_main(void *arg)
{
    (void)arg;
    const char *p = getenv("VICTORY_DIRTY_SHM");
    if (!p || !*p)
        return NULL;
    if (attach() != 0)
        return NULL;
    h32 = (uint32_t *)base;
    h64 = (uint64_t *)base;
    int ifd = bell_open();
    if (uffd_open() != 0)
        return NULL;
    reset_if_stale();
    store32(VD_O_STATE, 1);
    DBG("ready pid %d", (int)getpid());

    for (;;) {
        int s = next_posted();
        if (s >= 0 && !claim((uint32_t)s))
            s = -1;
        if (s < 0) {
            /* Block on the doorbell, and spin briefly after a request so a
             * burst of requests is answered without a wake each. */
            double spun = now_ms();
            while (now_ms() - spun < SPIN_US / 1000.0) {
                s = next_posted();
                if (s >= 0 && claim((uint32_t)s))
                    break;
                s = -1;
            }
            if (s < 0) {
                DBG("idle bell %d slots %u %u %u", ifd, slot_state(0), slot_state(1), slot_state(2));
                if (ifd >= 0) {
                    struct pollfd pf = {.fd = ifd, .events = POLLIN};
                    if (poll(&pf, 1, 10) > 0)
                        drain_bell(ifd);
                    continue;
                }
                usleep(100);
                continue;
            }
        }
        uint32_t slot = (uint32_t)s;
        DBG("claim slot %u", slot);
        double t0 = now_ms();
        int rc = process(slot);
        DBG("process rc %d", rc);
        if (rc == -2) {
            /* Not this process's request; the owner's helper answers it. */
            slot_store(slot, VD_S_STATE, VD_S_POSTED);
            return NULL;
        }
        if (rc == -1) {
            __atomic_store_n(slot32(slot, VD_S_N_PAGES), 0, __ATOMIC_RELEASE);
            __atomic_store_n(slot32(slot, VD_S_N_ALL), 0, __ATOMIC_RELEASE);
            __atomic_store_n(slot32(slot, VD_S_STATUS), VD_ST_UNSUPPORTED, __ATOMIC_RELEASE);
            __atomic_store_n(slot32(slot, VD_S_OVERFLOW), 0, __ATOMIC_RELEASE);
            double t1 = now_ms();
            __atomic_store_n(slot64(slot, VD_S_SCAN_US), (uint64_t)((t1 - t0) * 1000.0), __ATOMIC_RELEASE);
            __atomic_store_n(slot64(slot, VD_S_TOTAL_US), (uint64_t)((t1 - t0) * 1000.0), __ATOMIC_RELEASE);
            slot_store(slot, VD_S_STATE, VD_S_UNSUPPORTED);
            continue;
        }
        __atomic_store_n(slot32(slot, VD_S_N_PAGES), answer_pages, __ATOMIC_RELEASE);
        __atomic_store_n(slot32(slot, VD_S_N_ALL), answer_all, __ATOMIC_RELEASE);
        __atomic_store_n(slot32(slot, VD_S_OVERFLOW), answer_overflow ? 1u : 0u, __ATOMIC_RELEASE);
        __atomic_store_n(slot32(slot, VD_S_STATUS), VD_ST_OK, __ATOMIC_RELEASE);
        double t1 = now_ms();
        __atomic_store_n(slot64(slot, VD_S_SCAN_US), (uint64_t)((t1 - t0) * 1000.0), __ATOMIC_RELEASE);
        __atomic_store_n(slot64(slot, VD_S_TOTAL_US), (uint64_t)((t1 - t0) * 1000.0), __ATOMIC_RELEASE);
        add64(VD_O_REQUESTS, 1);
        add64(VD_O_PAGES, answer_pages);
        add64(VD_O_ALL, answer_all);
        slot_store(slot, VD_S_STATE, VD_S_DONE);
    }
    return NULL;
}

__attribute__((constructor)) static void vd_init(void)
{
    const char *on = getenv("VICTORY_DIRTY_SCAN");
    if (!on || strcmp(on, "1") != 0)
        return;
    if (!getenv("VICTORY_DIRTY_SHM"))
        return;
    pthread_t th;
    if (pthread_create(&th, NULL, collector_main, NULL) == 0)
        pthread_detach(th);
}
