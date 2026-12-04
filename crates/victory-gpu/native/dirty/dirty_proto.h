/* The exchange block between the PE layer (victory-gpu, src/watch/dirty.rs)
 * and the native helper that owns the userfaultfd write-protect context of the
 * same process.
 *
 * One file, created and sized by the helper, opened by the layer through Wine
 * (the path in VICTORY_DIRTY_SHM, unix form; the layer turns it into a Z:
 * path), mmapped by both. Plain integers, fixed offsets: the same layout is
 * written by the PE side and by this ELF side.
 *
 * A ring of VD_SLOTS request slots. The layer (the only producer) picks a
 * slot whose state is VD_S_FREE, writes the ranges and the ownership cookie,
 * stores the slot's seq, then stores state = VD_S_POSTED (release) and writes
 * eight bytes to the doorbell file named by VICTORY_DIRTY_SHM + ".bell" (the
 * helper blocks in inotify on it, so no thread spins when there is no work).
 * The helper (the only consumer) answers the slot: the written 4 KiB pages,
 * the ranges it answered whole, and its own times, then stores state =
 * VD_S_DONE or VD_S_UNSUPPORTED (release). The layer reads the answer and
 * stores state = VD_S_FREE (release); a POSTED or PROCESSING slot is never
 * reused, so a late answer cannot overwrite a newer request.
 *
 * Ownership: Proton inherits LD_PRELOAD into every process it starts, so
 * every process gets a helper thread. A request names a cookie address and
 * value, allocated by the layer in its own address space; the helper reads
 * /proc/self/mem at that address and answers only if the bytes match. The
 * winner claims owner_pid; every other helper stops for good at its first
 * request (the layer's own helper is the only one that ever sees the cookie).
 *
 * No pointers cross: everything is an offset from the base of the mapping.
 */
#ifndef VICTORY_DIRTY_PROTO_H
#define VICTORY_DIRTY_PROTO_H

#include <stdint.h>

#define VD_MAGIC 0x44534332u /* "DSC2" */
#define VD_VERSION 2u

#define VD_HEADER_BYTES 4096u

#define VD_SLOTS 8u
#define VD_SLOT_BYTES 128u
#define VD_SLOTS_OFF VD_HEADER_BYTES
#define VD_BUF_OFF (VD_SLOTS_OFF + VD_SLOTS * VD_SLOT_BYTES)

/* Per slot. */
#define VD_MAX_RANGES 1024u
#define VD_RANGE_BYTES 24u
#define VD_MAX_PAGES 65536u
#define VD_MAX_ALL 1024u

#define VD_SLOT_BUF_BYTES (VD_MAX_RANGES * VD_RANGE_BYTES + VD_MAX_PAGES * 8u + VD_MAX_ALL * 16u)
#define VD_FILE_BYTES (VD_BUF_OFF + VD_SLOTS * VD_SLOT_BUF_BYTES)

/* Header field offsets, shared with the Rust side. */
#define VD_O_MAGIC 0u
#define VD_O_VERSION 4u
#define VD_O_SLOTS 8u
#define VD_O_STATE 12u  /* helper_state: 0 booting, 1 ready */
#define VD_O_HELPER_PID 16u
#define VD_O_OWNER_PID 20u
#define VD_O_STOP 24u
#define VD_O_ERR 28u
#define VD_O_REQUESTS 32u
#define VD_O_SCAN_US 40u
#define VD_O_TOTAL_US 48u
#define VD_O_PAGES 56u
#define VD_O_ALL 64u
#define VD_O_OVERFLOWS 72u
#define VD_O_UNSUPPORTED 80u
#define VD_O_MAX_RANGES 88u
#define VD_O_MAX_PAGES 92u
#define VD_O_PAD0 96u
#define VD_O_PAD1 104u

/* Slot field offsets, from the slot's start. */
#define VD_S_SEQ 0u
#define VD_S_STATE 8u
#define VD_S_N_RANGES 12u
#define VD_S_N_PAGES 16u
#define VD_S_N_ALL 20u
#define VD_S_OVERFLOW 24u
#define VD_S_STATUS 28u
#define VD_S_SCAN_US 32u
#define VD_S_TOTAL_US 40u
#define VD_S_COOKIE_ADDR 48u
#define VD_S_COOKIE 56u

#define VD_S_FREE 0u
#define VD_S_POSTED 1u
#define VD_S_PROCESSING 2u
#define VD_S_DONE 3u
#define VD_S_UNSUPPORTED 4u
#define VD_S_FAILED 5u

/* status (slot VD_S_STATUS) */
#define VD_ST_OK 0u
#define VD_ST_UNSUPPORTED 1u
#define VD_ST_ERROR 2u

struct vd_range {
    uint64_t start, len;
    uint32_t flags, pad;
};

struct vd_list {
    uint64_t start, len;
};

#endif
