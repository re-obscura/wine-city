//! Cache programs left out on some frames (`VICTORY_CACHE_EVERY=<N>`; unset,
//! `0` or `off`: nothing is left out and every command is recorded as before).
//!
//! The title's frame caches — the cloud multi-scattering look-up table, the
//! sky radiance caches and the gathered in-scatter of the ray-marched
//! transparency — change slowly: they are rebuilt from the same probes and
//! the same sky every frame, with the light moving a little between them.
//! `docs/performance.md` has their prices (the diagnostics build inflates the
//! frame about 3x, so read the shares: `CS_CloudMultiScatteringCache` 27.1 ms
//! of the frame's 80.4 ms of compute dispatches, `CS_SkyRadianceCache` 8.8,
//! `CS_SkyRadianceCache_Camera_Gather` 6.5, the `CS_Gather_Classified_*`
//! family 1.8–5.6 each). A frame that is short of time can leave their
//! launches out altogether: the commands are not recorded, so the list pays
//! no front for them, and the passes that read their images read what the
//! frame before wrote (one or two frames of stale light, checked by picture
//! in a wave, not by a frame line).
//!
//! The programs are named in [`DEFAULT`] by their name in the shader
//! container (`crate::pipeline::container_names`: `CS_CloudMultiScatteringCache`
//! comes out of the container as `CS_CloudMultiScatteringCache_<hash>_Wrapped`).
//! `VICTORY_CACHE_EVERY_NAMES=a,b,c` replaces the list, for a wave that asks
//! about other programs; a name ending in `*` matches its family
//! (`CS_Gather_Classified_*` is `CS_Gather_Classified_0` through `_26`).
//!
//! The count is of **frames**, not of submissions: `crate::frame::current()`
//! is the title's own frame token, so every launch of a cache in a frame
//! agrees on whether the frame runs them, however many launches a frame has
//! and however the title splits its work over lists. With `N`, frames whose
//! number is a multiple of `N` run the caches and the others leave them out;
//! `N=1` runs them every frame, which is the command path without the switch.
//!
//! The shader and pipeline keys are untouched: this is not a translation, the
//! host pipelines are the ones the title asked for, and only the recording of
//! their dispatches is left out.
//!
//! shortcut: the recorded frame's replayer (`crate::replay`) writes its
//! commands itself, without the layer's dispatch path, so nothing here
//! reaches a replay; the wave runs the title. With `VICTORY_THIN=1` a list's
//! calls are translated by threads of ours shortly after they are recorded,
//! and the frame read is the one the translating thread runs at: if
//! translation lags the title's recording by a frame, two frames in a row may
//! run the caches or leave them out. Nothing breaks either way — a cache
//! skipped twice reads an image three frames old, one run twice is the
//! command path without the switch.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// The cache programs a frame may leave out, by their name in the container.
///
/// `CS_CloudMultiScatteringCache` is the cloud multi-scattering look-up
/// table (3 launches a frame, the most expensive compute of the frame);
/// `_TimeSliced` is the console's cheaper variant of it. The sky radiance
/// caches are `CS_SkyRadianceCache` (the probes' radiance) and
/// `CS_SkyRadianceCache_Camera_Gather` (its camera-side gather). The
/// `CS_Gather_Classified_*` family writes the in-scatter marched along rays,
/// which the `CS_ReconstructRaymarchClassified*` programs read the same
/// frame.
const DEFAULT: [&str; 5] = [
    "CS_CloudMultiScatteringCache",
    "CS_CloudMultiScatteringCache_TimeSliced",
    "CS_SkyRadianceCache",
    "CS_SkyRadianceCache_Camera_Gather",
    "CS_Gather_Classified_*",
];

/// How many frames a cache runs in (`VICTORY_CACHE_EVERY`): 0 or 1 runs it
/// every frame, 2 every other one, and so on. Read once.
pub(crate) fn every() -> u32 {
    static EVERY: OnceLock<u32> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let spec = std::env::var("VICTORY_CACHE_EVERY").unwrap_or_default();
        let every = parse_every(&spec);
        if every > 1 {
            tracing::info!(
                every,
                names = ?names(),
                "cache programs left out on frames that are not a multiple of this one (VICTORY_CACHE_EVERY): \
                 their commands are not recorded, their images are the ones the frame before wrote"
            );
        }
        every
    })
}

/// Whether the switch leaves any cache out at all (`VICTORY_CACHE_EVERY`
/// above 1): a container is looked through only when it does.
pub(crate) fn on() -> bool {
    every() > 1
}

/// `VICTORY_CACHE_EVERY`'s value: unset, empty, `0` and `off` are 0 (off);
/// a positive number is the period; anything else is 0 with a warning.
fn parse_every(spec: &str) -> u32 {
    let spec = spec.trim();
    if spec.is_empty() || spec == "0" || spec.eq_ignore_ascii_case("off") {
        return 0;
    }
    match spec.parse::<u32>() {
        Ok(every) => every,
        Err(_) => {
            tracing::warn!(spec, "VICTORY_CACHE_EVERY expects a number of frames; the caches run every frame");
            0
        }
    }
}

/// The programs left out, by their name in the container:
/// `VICTORY_CACHE_EVERY_NAMES` if it names any, [`DEFAULT`] otherwise. Read
/// once per process.
fn names() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let asked = std::env::var("VICTORY_CACHE_EVERY_NAMES").unwrap_or_default();
        let asked = parse_names(&asked);
        if asked.is_empty() {
            DEFAULT.iter().map(|name| (*name).to_owned()).collect()
        } else {
            asked
        }
    })
}

/// A list of names, comma separated, trimmed, empty ones dropped.
fn parse_names(spec: &str) -> Vec<String> {
    spec.split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether a program of the container is one of the caches.
pub(crate) fn is_cache(container: &[u8]) -> bool {
    let names = names();
    crate::pipeline::container_names(container)
        .iter()
        .any(|program| names.iter().any(|name| matches(program, name)))
}

/// Whether the container's `program` is `name`, or of the family `name`
/// ends with `*`.
///
/// A container names its programs `<program>_<hash>_Wrapped`
/// (`CS_CloudMultiScatteringCache_bc6ea203_Wrapped`), so the hash and the
/// wrapping are taken off before the compare: a name is a whole program, not
/// a prefix of a longer one (`CS_SkyRadianceCache` is not
/// `CS_SkyRadianceCache_Camera_Gather`).
fn matches(program: &str, name: &str) -> bool {
    let base = base_name(program);
    match name.strip_suffix('*') {
        Some(family) => base.starts_with(family),
        None => base == name,
    }
}

/// A program's name without the container's `_<hash>_Wrapped`.
fn base_name(program: &str) -> &str {
    let Some(at) = program.find("_Wrapped") else {
        return program;
    };
    let head = &program[..at];
    match head.rsplit_once('_') {
        Some((name, hash)) if hash.len() == 8 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()) => name,
        _ => head,
    }
}

/// Whether a cache's launch at `frame` is left out: frames that are not a
/// multiple of `every`. `every` of 0 or 1 leaves nothing out.
fn skip_frame(frame: u64, every: u32) -> bool {
    every > 1 && frame % u64::from(every) != 0
}

/// Whether a cache's launch now is left out ([`skip_frame`] at the title's
/// frame token). False with the switch off, before anything is read.
pub(crate) fn skip_now() -> bool {
    let every = every();
    every > 1 && skip_frame(crate::frame::current(), every)
}

/// Cache launches since the last line, and the ones left out of them.
static RUNS: AtomicU64 = AtomicU64::new(0);
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Counts a launch of a cache program, left out or not, and says the line
/// once a second.
pub(crate) fn note(skipped: bool) {
    RUNS.fetch_add(1, Ordering::Relaxed);
    if skipped {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
    }
    each_second();
}

/// Says [`line`] once a second, from the launches themselves.
fn each_second() {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    static SECOND: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_secs();
    let last = SECOND.load(Ordering::Relaxed);
    if now > last && SECOND.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        line();
    }
}

/// The counts since the last line.
fn line() {
    let runs = RUNS.swap(0, Ordering::Relaxed);
    let left_out = LEFT_OUT.swap(0, Ordering::Relaxed);
    if runs > 0 {
        tracing::info!(
            frame = crate::frame::current(),
            "cache throttle: {left_out} skipped of {runs} named runs (every {} frames; the images are those of \
             the last frame that ran them)",
            every().max(1)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A container names a program as `CS_Foo_<8 hex>_Wrapped`, and the
    /// parsers find it.
    #[test]
    fn program_names_lose_their_hash_and_wrapping() {
        assert_eq!(base_name("CS_CloudMultiScatteringCache_bc6ea203_Wrapped"), "CS_CloudMultiScatteringCache");
        assert_eq!(base_name("CS_Gather_Classified_18_255b235d_Wrapped"), "CS_Gather_Classified_18");
        // Not a container's wrapping: the name is as it is.
        assert_eq!(base_name("CS_Foo"), "CS_Foo");
        assert_eq!(base_name("CS_Foo_1_2_3_Wrapped"), "CS_Foo_1_2_3");
    }

    #[test]
    fn a_name_is_a_whole_program_and_a_star_is_its_family() {
        let camera = "CS_SkyRadianceCache_Camera_Gather_8421f5b6_Wrapped";
        assert!(matches(camera, "CS_SkyRadianceCache_Camera_Gather"));
        assert!(matches(camera, "CS_SkyRadianceCache_*"));
        // Every other program of the family is not the one named.
        let blur = "CS_SkyRadianceCache_Camera_BlurAndApply_458ea59f_Wrapped";
        assert!(!matches(blur, "CS_SkyRadianceCache_Camera_Gather"));
        assert!(!matches(blur, "CS_SkyRadianceCache"));
        assert!(matches(blur, "CS_SkyRadianceCache_*"));
        let gathered = "CS_Gather_Classified_18_255b235d_Wrapped";
        assert!(matches(gathered, "CS_Gather_Classified_*"));
        assert!(!matches(gathered, "CS_Gather_Classified"));
        assert!(!matches("CS_CloudMultiScatteringCache_bc6ea203_Wrapped", "CS_CacheMultiScattering"));
    }

    #[test]
    fn a_container_is_asked_for_its_caches_by_name() {
        // Message, module and the two programs, as a container holds them.
        let container = b"\0DXIL\0CS_Gather_Classified_18_255b235d_Wrapped\0CS_CloudMultiScatteringCache_bc6ea203_Wrapped\0";
        assert!(is_cache(container));
        let other = b"\0CS_Tree_BatchCull_0123456789abcdef_Wrapped\0";
        assert!(!is_cache(other));
    }

    #[test]
    fn the_switch_reads_frames_and_off_is_off() {
        assert_eq!(parse_every(""), 0);
        assert_eq!(parse_every(" 0 "), 0);
        assert_eq!(parse_every("off"), 0);
        assert_eq!(parse_every("OFF"), 0);
        assert_eq!(parse_every("1"), 1);
        assert_eq!(parse_every("2"), 2);
        assert_eq!(parse_every(" 3 "), 3);
        assert_eq!(parse_every("fast"), 0);
        assert_eq!(parse_every("-2"), 0);
    }

    #[test]
    fn nothing_is_left_out_with_the_switch_off_or_every_first_frame() {
        // Unset, `0` and `1` keep every command: the path without the switch.
        for frame in 0..10 {
            assert!(!skip_frame(frame, 0), "frame {frame}");
            assert!(!skip_frame(frame, 1), "frame {frame}");
        }
    }

    #[test]
    fn a_period_leaves_out_the_frames_between_its_own() {
        // N=2: frames 1, 3, 5, ... are left out; 0, 2, 4 run.
        let left: Vec<u64> = (0..6).filter(|&f| skip_frame(f, 2)).collect();
        assert_eq!(left, [1, 3, 5]);
        // N=3: two frames of three are left out.
        let left: Vec<u64> = (0..7).filter(|&f| skip_frame(f, 3)).collect();
        assert_eq!(left, [1, 2, 4, 5]);
        // Any number of launches in one frame agree: the frame decides.
        assert!(skip_frame(7, 2) && skip_frame(7, 2) && skip_frame(7, 2));
    }

    #[test]
    fn the_list_of_names_is_a_list_and_the_default_stands_in() {
        assert_eq!(parse_names(""), Vec::<String>::new());
        assert_eq!(parse_names(" , "), Vec::<String>::new());
        assert_eq!(
            parse_names(" CS_One , ,CS_Two_* "),
            vec!["CS_One".to_owned(), "CS_Two_*".to_owned()]
        );
        // Every default name parses back into a name the matcher knows.
        for name in DEFAULT {
            assert!(!name.is_empty());
            assert_eq!(parse_names(name), vec![name.to_owned()]);
        }
    }
}
