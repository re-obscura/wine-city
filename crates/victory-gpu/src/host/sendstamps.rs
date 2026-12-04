//! Diagnostics: how long each submission ran on the card
//! (`VICTORY_GPU_STAMPS=1`), one line a second with the other lines.
//!
//! A submission is sent with little lists of ours around it: one that
//! stamps a tick on the card before its work, one between the title's lists
//! and the ones the layer adds after them, one after our card-step list,
//! when there is one, and one at the end that resolves the ticks into a
//! buffer the PC reads. With the switch off nothing is made, nothing is
//! inserted, and no submission is changed.
//!
//! Beside each time the slot keeps what the submission was, so that the
//! lines can say where the card's time went: the thread that sent it (the
//! title's, or one of ours), the queue it came from (Direct3D's direct,
//! compute or copy), whether its lists began with a wait for a memory
//! value, the frame it belongs to and how many lists it had. The ticks
//! split the submission's time into the title's own lists and the layer's
//! (a card-step list ahead of them, a compare or hash list after them).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::core::Interface;

use super::*;

/// Submissions stamped in a window (a second or so); past them, none are
/// taken until the next line.
const MOST: usize = 512;

/// Ticks a slot keeps: ahead, after our card-step list, before our list
/// after the title's, and behind, which resolves them.
const TICKS: usize = 4;

/// The slot had our card-step list ahead of the title's lists.
pub(super) const OWN: u32 = 1 << 0;
/// The slot had our compare or hash list after the title's lists.
pub(super) const OUR: u32 = 1 << 1;

/// The most a submission's time may be to count as "over 30 ms" in the
/// line by kind: the frame of a title at sixty a second is below it.
const LONG: f64 = 30.0;

/// What a stamped submission was, as bits. The thread and the work come
/// first, the queue the submission came from is kept apart from them (two
/// bits of its own), so the lines can say both.
pub(super) mod kind {
    /// Sent by the thread that makes the frame's submissions.
    pub(crate) const FRAME: u8 = 1 << 0;
    /// Sent by a thread of ours, not the title's (`crate::queue::behind`).
    pub(crate) const LANE: u8 = 1 << 1;
    /// The present's copy (`Host::execute_own`), sent ahead of the frame.
    pub(crate) const PRESENT: u8 = 1 << 2;
    /// The submission was sent ahead and not waited for (`VICTORY_LATE_WAIT`).
    pub(crate) const AHEAD: u8 = 1 << 3;
    /// Nothing more known: a submission of ours outside the frame's path
    /// (with no bit of its own, the queue's alone).
    pub(crate) const OTHER: u8 = 0;

    /// The bits the queue a submission came from keeps: Direct3D's list
    /// type, as `create` was given it.
    pub(crate) const Q_DIRECT: u8 = 1 << 4;
    pub(crate) const Q_COMPUTE: u8 = 2 << 4;
    pub(crate) const Q_COPY: u8 = 3 << 4;
    const Q_MASK: u8 = 0b11 << 4;

    /// The queue bits of a title queue of `kind` (`D3D12_COMMAND_LIST_TYPE`:
    /// direct 0, compute 2, copy 3; anything else is taken for direct).
    pub(crate) fn queue(kind: u32) -> u8 {
        match kind {
            2 => Q_COMPUTE,
            3 => Q_COPY,
            _ => Q_DIRECT,
        }
    }

    /// The queue's name for the lines.
    pub(crate) fn queue_name(kind: u8) -> &'static str {
        match kind & Q_MASK {
            Q_COMPUTE => "compute queue",
            Q_COPY => "copy queue",
            _ => "direct queue",
        }
    }

    /// Whether the queue a submission came from was a compute or a copy one
    /// (the line's "copy" kind: a submission of the title's not on its
    /// graphics queue).
    pub(crate) fn copy_queue(kind: u8) -> bool {
        matches!(kind & Q_MASK, Q_COMPUTE | Q_COPY)
    }
}

/// The kind's name in the lines: the thread and the work first, then the
/// queue only where it is what makes the submission stand out.
fn label(kind: u8) -> &'static str {
    if kind & kind::PRESENT != 0 {
        "present"
    } else if kind & kind::LANE != 0 {
        "relay"
    } else if kind::copy_queue(kind) {
        "copy"
    } else if kind & kind::FRAME != 0 {
        "frame"
    } else {
        "other"
    }
}

/// Whether this thread is one of ours, not the title's
/// (`crate::queue::behind::ours`), for the slot's kind.
pub(super) fn ours() -> bool {
    crate::queue::our_thread()
}

/// What one stamped submission did, as the line reads it back.
struct Taken {
    ms: f64,
    /// Of it, the title's own lists (and their preludes) and ours.
    title_ms: f64,
    ours_ms: f64,
    lists: u32,
    kind: u8,
    /// The frame the submission belongs to (`crate::frame::current`).
    frame: u64,
    number: u64,
    /// The lists of the submission that began with a wait for a memory
    /// value (`crate::list::cut`; held by the queue until it was met).
    waiting: u32,
    /// Which of ours the submission had ([`OWN`], [`OUR`]).
    marks: u32,
}

struct Stamps {
    /// Our lists, four a slot: ahead, after our card-step list, before our
    /// lists after the title's, behind.
    lists: Vec<ID3D12CommandList>,
    /// What the list behind resolves into: four ticks a slot.
    back: *mut u64,
    /// The card's ticks a second.
    frequency: u64,
    /// The heap, the buffer and the allocator the lists were recorded on.
    _kept: (ID3D12CommandAllocator, ID3D12QueryHeap, ID3D12Resource),
}

// SAFETY: free-threaded objects, and a mapping only read.
unsafe impl Send for Stamps {}
// SAFETY: as above.
unsafe impl Sync for Stamps {}

static STAMPS: OnceLock<Option<Stamps>> = OnceLock::new();
/// The slot of the next submission.
static NEXT: AtomicUsize = AtomicUsize::new(0);
/// The submission number each slot's stamps belong to (0: not stamped).
static NUMBERS: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
/// The command lists each slot's submission was sent with (not counting the
/// two stamp lists).
static LISTS: [AtomicU32; MOST] = [const { AtomicU32::new(0) }; MOST];
/// What kind of submission it was ([`kind`]).
static KINDS: [AtomicU32; MOST] = [const { AtomicU32::new(0) }; MOST];
/// The frame it belonged to (`crate::frame::current`).
static FRAMES: [AtomicU64; MOST] = [const { AtomicU64::new(0) }; MOST];
/// How many of its lists began with a wait for a memory value.
static WAITING: [AtomicU32; MOST] = [const { AtomicU32::new(0) }; MOST];
/// Which of ours the submission carried ([`OWN`], [`OUR`]).
static MARKS: [AtomicU32; MOST] = [const { AtomicU32::new(0) }; MOST];
/// The last submission number the lines have counted.
static REPORTED: AtomicU64 = AtomicU64::new(0);

/// Whether each submission is timed on the card (`VICTORY_GPU_STAMPS=1`):
/// two lists around it, and a line a second with the times.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GPU_STAMPS"))
}

/// A slot for this submission's ticks: the lists that go ahead of it, the
/// two that split it, and the one that goes behind (`None` with the switch
/// off, once the window is full, or while the slot's last stamps are still
/// on the card).
///
/// `kind` is what the submission was ([`kind`], with the queue's bits),
/// `waiting` how many of its lists began with a wait for a memory value,
/// and `marks` which of ours it carries ([`OWN`], [`OUR`]).
pub(super) fn take(submission: u64, lists: usize, kind: u8, waiting: usize, marks: u32) -> Option<usize> {
    if !on() {
        return None;
    }
    let stamps = STAMPS.get_or_init(|| {
        make().or_else(|| {
            tracing::warn!("VICTORY_GPU_STAMPS=1, but no timestamp heap could be made: submissions are not timed");
            None
        })
    });
    stamps.as_ref()?;
    let at = NEXT.fetch_add(1, Ordering::AcqRel);
    if at >= MOST {
        return None;
    }
    // A slot whose submission the card has not finished is not written over:
    // the read-back would then be of two submissions at once.
    let was = NUMBERS[at].load(Ordering::Relaxed);
    if was != 0 && was > FINISHED.load(Ordering::Acquire) {
        return None;
    }
    // The number goes last: the line reads it first, and what it says about
    // the submission has to be there by then.
    KINDS[at].store(u32::from(kind), Ordering::Relaxed);
    FRAMES[at].store(crate::frame::current(), Ordering::Relaxed);
    WAITING[at].store(waiting.min(u32::MAX as usize) as u32, Ordering::Relaxed);
    MARKS[at].store(marks, Ordering::Relaxed);
    LISTS[at].store(lists.min(u32::MAX as usize) as u32, Ordering::Relaxed);
    NUMBERS[at].store(submission, Ordering::Relaxed);
    Some(at)
}

/// One of the slot's four lists, by its place in the slot.
fn list(at: usize, which: usize) -> Option<ID3D12CommandList> {
    STAMPS.get()?.as_ref()?.lists.get(TICKS * at + which).cloned()
}

/// The list that stamps a tick before the submission at a slot: it goes
/// first of that submission's lists.
pub(super) fn ahead(at: usize) -> Option<ID3D12CommandList> {
    list(at, 0)
}

/// The list that stamps a tick after our card-step list at a slot: it goes
/// between that list and the title's.
pub(super) fn own_end(at: usize) -> Option<ID3D12CommandList> {
    list(at, 1)
}

/// The list that stamps a tick before our lists that follow the title's:
/// it goes between the last title list and the first of ours.
pub(super) fn middle(at: usize) -> Option<ID3D12CommandList> {
    list(at, 2)
}

/// The list that stamps a tick after the submission at a slot and resolves
/// all four: it goes last of that submission's lists.
pub(super) fn behind(at: usize) -> Option<ID3D12CommandList> {
    list(at, 3)
}

fn make() -> Option<Stamps> {
    let host = host()?;
    let (buffer, back) = host.shared_buffer(8 * TICKS as u64 * MOST as u64)?;
    // SAFETY: plain object creation; a fresh mapping of that size.
    unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        host.device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: TICKS as u32 * MOST as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
        let heap = heap?;
        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).ok()?;
        let mut lists = Vec::with_capacity(TICKS * MOST);
        for tick in 0..TICKS as u32 * MOST as u32 {
            let list: ID3D12GraphicsCommandList =
                host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).ok()?;
            list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, tick);
            if tick % TICKS as u32 == TICKS as u32 - 1 {
                // The last of a slot's lists brings all four of its ticks.
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, tick + 1 - TICKS as u32, TICKS as u32, &buffer, u64::from(tick + 1 - TICKS as u32) * 8);
            }
            list.Close().ok()?;
            lists.push(list.cast().ok()?);
        }
        let frequency = host.queue.GetTimestampFrequency().unwrap_or(0);
        if frequency == 0 {
            return None;
        }
        Some(Stamps { lists, back: back.cast(), frequency, _kept: (allocator, heap, buffer) })
    }
}

/// Which length bucket `ms` falls in: `≤0.5`, `≤2`, `≤8`, `≤16`, `≤24`,
/// `≤33`, `>33` (the seventh for anything longer).
fn bucket(ms: f64) -> usize {
    const BOUNDS: [f64; 6] = [0.5, 2.0, 8.0, 16.0, 24.0, 33.0];
    BOUNDS.iter().position(|&bound| ms <= bound).unwrap_or(BOUNDS.len())
}

/// The line by kind: for each of the kinds the submissions were put in, how
/// many there were, how long they took together, the longest and how many
/// went over [`LONG`].
fn by_kind(times: &[Taken]) -> String {
    const NAMES: [&str; 5] = ["frame", "relay", "present", "copy", "other"];
    let parts: Vec<String> = NAMES
        .iter()
        .map(|name| {
            let of: Vec<&Taken> = times.iter().filter(|t| label(t.kind) == *name).collect();
            let sum = of.iter().map(|t| t.ms).fold(0.0, |sum, ms| sum + ms);
            let longest = of.iter().map(|t| t.ms).fold(0.0, f64::max);
            let over = of.iter().filter(|t| t.ms > LONG).count();
            format!(
                "{name} {} submissions {sum:.1} ms in all (longest {longest:.2} ms, {over} of them over 30 ms)",
                of.len()
            )
        })
        .collect();
    format!("GPU stamps by kind: {}", parts.join(", "))
}

/// The title's share of a submission's ticks and ours, in milliseconds:
/// `ticks` are ahead, after our card-step list, before our lists after the
/// title's, and behind; `marks` says which of the middle two were put in.
fn split(ticks: &[u64; TICKS], marks: u32, frequency: u64) -> (f64, f64) {
    let ms = |from: u64, to: u64| to.saturating_sub(from) as f64 * 1e3 / frequency.max(1) as f64;
    let start = if marks & OWN != 0 { ticks[1] } else { ticks[0] };
    let end = if marks & OUR != 0 { ticks[2] } else { ticks[3] };
    let mut ours = 0.0;
    if marks & OWN != 0 {
        ours += ms(ticks[0], ticks[1]);
    }
    if marks & OUR != 0 {
        ours += ms(ticks[2], ticks[3]);
    }
    (ms(start, end), ours)
}

/// The line of what the title's lists and ours took, for the submissions of
/// `which` kind: how much the title's own lists ran, how many submissions
/// had ours, and how much ours took.
fn together(times: &[Taken], which: &str, phrase: &str) -> String {
    let of: Vec<&Taken> = times.iter().filter(|t| label(t.kind) == which).collect();
    let title = of.iter().map(|t| t.title_ms).fold(0.0, |sum, ms| sum + ms);
    let ours = of.iter().map(|t| t.ours_ms).fold(0.0, |sum, ms| sum + ms);
    let longest = of.iter().map(|t| t.ours_ms).fold(0.0, f64::max);
    let had = of.iter().filter(|t| t.marks != 0).count();
    format!(
        "GPU stamps, {phrase} own and ours: title lists {title:.1} ms in all ({had} of {} submissions had ours), our lists {ours:.1} ms in all (longest {longest:.2} ms)",
        of.len()
    )
}

/// The line by length: how many of the submission went into each bucket.
fn by_length(times: &[Taken]) -> String {
    let mut counts = [0usize; 7];
    for t in times {
        counts[bucket(t.ms)] += 1;
    }
    format!(
        "GPU stamps by length: ≤0.5 ms: {}, ≤2: {}, ≤8: {}, ≤16: {}, ≤24: {}, ≤33: {}, >33: {} (of {})",
        counts[0],
        counts[1],
        counts[2],
        counts[3],
        counts[4],
        counts[5],
        counts[6],
        times.len()
    )
}

/// The five longest, each with what it was: the kind, the queue, the lists
/// it had (and how many of them waited), the title's time and ours, and the
/// frame and submission.
fn longest(times: &[Taken]) -> String {
    let top: Vec<String> = times
        .iter()
        .take(5)
        .map(|t| {
            format!(
                "{:.2} ms (kind {}, {}, {} lists, {} waiting, title {:.2} ms + ours {:.2} ms, frame {}, submission {})",
                t.ms,
                label(t.kind),
                kind::queue_name(t.kind),
                t.lists,
                t.waiting,
                t.title_ms,
                t.ours_ms,
                t.frame,
                t.number
            )
        })
        .collect();
    format!("GPU stamps, the longest five in detail: {}", top.join(", "))
}

/// The line of the frame lines, about once a second: how long the
/// submissions of the window ran on the card, and the longest of them.
pub(crate) fn line() {
    let Some(Some(stamps)) = STAMPS.get() else {
        return;
    };
    let finished = FINISHED.load(Ordering::Acquire);
    let reported = REPORTED.load(Ordering::Relaxed);
    let taken = NEXT.load(Ordering::Relaxed).min(MOST);
    let mut times: Vec<Taken> = Vec::new();
    for at in 0..taken {
        let number = NUMBERS[at].load(Ordering::Relaxed);
        if number == 0 || number <= reported || number > finished {
            continue;
        }
        // SAFETY: the card has run all four ticks of this submission and
        // resolved them (its number is not past `FINISHED`), and no slot is
        // taken again until the window is closed below.
        let ticks = unsafe {
            [
                *stamps.back.add(TICKS * at),
                *stamps.back.add(TICKS * at + 1),
                *stamps.back.add(TICKS * at + 2),
                *stamps.back.add(TICKS * at + 3),
            ]
        };
        if ticks[3] <= ticks[0] {
            continue;
        }
        let marks = MARKS[at].load(Ordering::Relaxed);
        let (title_ms, ours_ms) = split(&ticks, marks, stamps.frequency);
        let ms = (ticks[3] - ticks[0]) as f64 * 1e3 / stamps.frequency.max(1) as f64;
        times.push(Taken {
            ms,
            title_ms,
            ours_ms,
            lists: LISTS[at].load(Ordering::Relaxed),
            kind: KINDS[at].load(Ordering::Relaxed) as u8,
            frame: FRAMES[at].load(Ordering::Relaxed),
            number,
            waiting: WAITING[at].load(Ordering::Relaxed),
            marks,
        });
    }
    NEXT.store(0, Ordering::Release);
    REPORTED.store(finished, Ordering::Relaxed);
    if times.is_empty() {
        return;
    }
    let sum: f64 = times.iter().map(|t| t.ms).sum();
    let mean = sum / times.len() as f64;
    times.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    let (longest_ms, lists) = (times[0].ms, times[0].lists);
    tracing::info!(
        "GPU stamps: {} submissions, {sum:.1} ms in all, the longest {longest_ms:.2} ms ({lists} lists), {mean:.2} ms on average",
        times.len()
    );
    let top: Vec<String> = times.iter().take(5).map(|t| format!("{:.2} ms ({} lists)", t.ms, t.lists)).collect();
    tracing::info!("GPU stamps, the longest five: {}", top.join(", "));
    tracing::info!("{}", by_kind(&times));
    tracing::info!("{}", by_length(&times));
    tracing::info!("{}", together(&times, "frame", "the frame's"));
    tracing::info!("{}", together(&times, "copy", "the compute queue's"));
    tracing::info!("{}", longest(&times));
}

#[cfg(test)]
mod tests {
    use super::kind::{FRAME, LANE, PRESENT, Q_COMPUTE, Q_COPY, Q_DIRECT};
    use super::*;

    fn taken(ms: f64, title: f64, ours: f64, marks: u32, lists: u32, kind: u8, frame: u64, number: u64, waiting: u32) -> Taken {
        Taken { ms, title_ms: title, ours_ms: ours, lists, kind, frame, number, waiting, marks }
    }

    #[test]
    fn the_queue_bits_are_the_list_type_and_are_read_back_by_name() {
        assert_eq!(kind::queue(0), Q_DIRECT, "direct");
        assert_eq!(kind::queue(2), Q_COMPUTE, "compute");
        assert_eq!(kind::queue(3), Q_COPY, "copy");
        assert_eq!(kind::queue(1), Q_DIRECT, "a bundle is no queue type: direct");
        assert_eq!(kind::queue_name(Q_DIRECT), "direct queue");
        assert_eq!(kind::queue_name(Q_COMPUTE), "compute queue");
        assert_eq!(kind::queue_name(Q_COPY), "copy queue");
        // The kind's other bits do not move the queue's.
        assert_eq!(kind::queue_name(FRAME | PRESENT | LANE | Q_COPY), "copy queue");
        assert!(kind::copy_queue(FRAME | Q_COMPUTE), "a compute queue is the line's copy kind");
        assert!(kind::copy_queue(FRAME | Q_COPY));
        assert!(!kind::copy_queue(FRAME | Q_DIRECT), "the graphics queue is not");
    }

    #[test]
    fn a_submissions_kind_says_whose_it_is_and_what_it_is() {
        assert_eq!(label(FRAME | Q_DIRECT), "frame");
        assert_eq!(label(FRAME | LANE | Q_DIRECT), "relay");
        assert_eq!(label(PRESENT | Q_DIRECT), "present");
        assert_eq!(label(PRESENT | LANE | Q_DIRECT), "present");
        assert_eq!(label(FRAME | Q_COMPUTE), "copy");
        assert_eq!(label(FRAME | Q_COPY), "copy");
        assert_eq!(label(Q_DIRECT), "other");
        // Ahead alone changes nothing of whose it is.
        assert_eq!(label(FRAME | kind::AHEAD | Q_DIRECT), "frame");
    }

    #[test]
    fn the_length_buckets_end_where_they_say_including_the_edges() {
        assert_eq!(bucket(0.0), 0);
        assert_eq!(bucket(0.5), 0, "half a millisecond is in the first");
        assert_eq!(bucket(0.51), 1);
        assert_eq!(bucket(2.0), 1);
        assert_eq!(bucket(8.0), 2);
        assert_eq!(bucket(16.0), 3);
        assert_eq!(bucket(24.0), 4);
        assert_eq!(bucket(32.0), 5);
        assert_eq!(bucket(33.0), 5, "thirty-three is not past thirty-three");
        assert_eq!(bucket(33.01), 6);
    }

    #[test]
    fn the_ticks_split_into_the_titles_share_and_ours() {
        // A million ticks a second: a tick is a thousandth of a millisecond.
        const HZ: u64 = 1_000_000;
        // Ahead, after our card-step list, before our lists after the
        // title's, behind.
        let both = [0, 2_000, 10_000, 12_000];
        assert_eq!(split(&both, OWN | OUR, HZ), (8.0, 4.0));
        // Without our lists the middle ticks are not there.
        assert_eq!(split(&[0, 0, 0, 5_000], 0, HZ), (5.0, 0.0));
        // Only our card-step list ahead of the title's.
        assert_eq!(split(&[0, 3_000, 0, 7_000], OWN, HZ), (4.0, 3.0));
        // Only our compare list after the title's.
        assert_eq!(split(&[0, 0, 4_000, 9_000], OUR, HZ), (4.0, 5.0));
        // The end is never before the start (a tick read as zero).
        assert_eq!(split(&[5_000, 0, 0, 4_000], 0, HZ), (0.0, 0.0));
    }

    fn sample() -> Vec<Taken> {
        vec![
            taken(0.5, 0.5, 0.0, 0, 3, FRAME | Q_DIRECT, 3589, 1231, 0),
            taken(0.4, 0.4, 0.0, 0, 1, FRAME | Q_DIRECT, 3589, 1232, 0),
            taken(32.0, 30.0, 2.0, OUR, 5, FRAME | Q_DIRECT, 3589, 1234, 2),
            taken(33.0, 33.0, 0.0, 0, 2, PRESENT | kind::AHEAD | Q_DIRECT, 3589, 1235, 0),
            taken(40.0, 35.0, 5.0, OWN | OUR, 11, FRAME | Q_COMPUTE, 3590, 1236, 0),
        ]
    }

    #[test]
    fn the_length_line_counts_the_fixed_set() {
        let line = by_length(&sample());
        assert_eq!(
            line,
            "GPU stamps by length: ≤0.5 ms: 2, ≤2: 0, ≤8: 0, ≤16: 0, ≤24: 0, ≤33: 2, >33: 1 (of 5)"
        );
    }

    #[test]
    fn the_kind_line_sums_by_kind_and_counts_those_over_thirty() {
        let line = by_kind(&sample());
        assert_eq!(
            line,
            "GPU stamps by kind: frame 3 submissions 32.9 ms in all (longest 32.00 ms, 1 of them over 30 ms), \
             relay 0 submissions 0.0 ms in all (longest 0.00 ms, 0 of them over 30 ms), \
             present 1 submissions 33.0 ms in all (longest 33.00 ms, 1 of them over 30 ms), \
             copy 1 submissions 40.0 ms in all (longest 40.00 ms, 1 of them over 30 ms), \
             other 0 submissions 0.0 ms in all (longest 0.00 ms, 0 of them over 30 ms)"
        );
    }

    #[test]
    fn the_longest_five_line_says_what_each_submission_was() {
        let mut times = sample();
        times.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        let line = longest(&times);
        assert_eq!(
            line,
            "GPU stamps, the longest five in detail: 40.00 ms (kind copy, compute queue, 11 lists, 0 waiting, title 35.00 ms + ours 5.00 ms, frame 3590, submission 1236), \
             33.00 ms (kind present, direct queue, 2 lists, 0 waiting, title 33.00 ms + ours 0.00 ms, frame 3589, submission 1235), \
             32.00 ms (kind frame, direct queue, 5 lists, 2 waiting, title 30.00 ms + ours 2.00 ms, frame 3589, submission 1234), \
             0.50 ms (kind frame, direct queue, 3 lists, 0 waiting, title 0.50 ms + ours 0.00 ms, frame 3589, submission 1231), \
             0.40 ms (kind frame, direct queue, 1 lists, 0 waiting, title 0.40 ms + ours 0.00 ms, frame 3589, submission 1232)"
        );
    }

    #[test]
    fn the_lines_of_the_titles_share_and_ours_sum_the_fixed_set() {
        let line = together(&sample(), "frame", "the frame's");
        assert_eq!(
            line,
            "GPU stamps, the frame's own and ours: title lists 30.9 ms in all (1 of 3 submissions had ours), \
             our lists 2.0 ms in all (longest 2.00 ms)"
        );
        let line = together(&sample(), "copy", "the compute queue's");
        assert_eq!(
            line,
            "GPU stamps, the compute queue's own and ours: title lists 35.0 ms in all (1 of 1 submissions had ours), \
             our lists 5.0 ms in all (longest 5.00 ms)"
        );
        // A kind with no submission in the set says so, in the same shape.
        let line = together(&sample(), "relay", "the relay's");
        assert_eq!(
            line,
            "GPU stamps, the relay's own and ours: title lists 0.0 ms in all (0 of 0 submissions had ours), \
             our lists 0.0 ms in all (longest 0.00 ms)"
        );
    }
}
