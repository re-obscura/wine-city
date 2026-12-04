//! The cache folder's pipeline book across a change of the translator
//! (`VICTORY_KEEP_PIPELINE_BOOK=1`, ported by meaning from VIctory-NVIDIA's
//! `d2b07206` and `e1251c31`).
//!
//! The title's pipeline book holds the title's own code and nothing of the
//! translator: `pipelines/known-shaders.bin` (stage, hash, container),
//! `pipelines/known-pipelines.bin` (key, the shaders' stages and hashes, the
//! pipeline state) and the lists `early-pipelines.txt` (the pipelines
//! earlier runs drew with) and `slow-pipelines.txt` (what took long to
//! make). It outlives a change of the translator: a preload makes the host
//! pipelines of it again for the new translator, instead of the title
//! compiling them on the fly while it plays.
//!
//! What does depend on the translator is deleted when `translator.txt` names
//! another one, or is not there (a cache from before this check): the
//! translations in `shaders/`, kept under a key of the translator and its
//! settings, so another translator's are never read and hold only disk space.
//! The mark then names this translator. A cache of the same translator is
//! left alone, and `VICTORY_KEEP_OLD_SHADERS=1` deletes nothing at all.
//!
//! The compiled host pipelines (`pipelines/host-pipelines.bin`) are kept: a
//! pipeline's name in the library is a hash of the description it was made
//! from, the translated DXIL included (`library::name`), so an entry of
//! another translation is never loaded — and the entries a change of the
//! translator leaves unchanged still serve the next start (run 87 loaded
//! 2,973 of its 3,001 from the library the run before a translator change
//! had saved, `loaded=3001` in run 86). Upstream deletes it there, where the
//! library is 1.3 GB of mostly dead bytes; ours is 1.5 MB and mostly live.
//!
//! The records of work done (`warm-done.txt`, `warm-bad.txt`,
//! `refused-pipelines.txt`) name the translator and driver of each line
//! themselves, so they are kept like the book: a line of another translator
//! is never read.
//!
//! Unlike upstream, a cache folder the caller named (`VICTORY_CACHE_DIR`) is
//! cleaned too: a named cache here is one build's own (the lab's waves), and
//! what it holds of another translator is never read by this one. A cache
//! shared between builds (`VICTORY_AB`, benches) keeps everything with
//! `VICTORY_KEEP_OLD_SHADERS=1`.
//!
//! Off by default: without `VICTORY_KEEP_PIPELINE_BOOK=1` a start or a
//! preload does nothing here, as before.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

/// `VICTORY_KEEP_PIPELINE_BOOK=1`: a change of the translator keeps the
/// title's pipeline book and deletes only another translator's translations.
/// Also read: [`preload_needed`] tells a start that the book is there but no
/// host pipelines were made from it.
pub const FLAG: &str = "VICTORY_KEEP_PIPELINE_BOOK";

/// `VICTORY_KEEP_OLD_SHADERS=1`: deletes nothing, the book or not.
const KEEP_OLD: &str = "VICTORY_KEEP_OLD_SHADERS";

/// The translator the cache's translations were made by (a name of the
/// translator and its settings, never what is told of the card: see
/// `victory-gpu`'s `shader_cache::translator_id`).
pub const MARK: &str = "translator.txt";

/// The title's pipeline book beside it: what a preload makes pipelines from.
const BOOK: &str = "known-pipelines.bin";

/// What [`refresh`] found in the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refresh {
    /// The cache already names this translator: nothing was touched.
    Same,
    /// Another translator's translations were deleted (`freed` bytes; 0 when
    /// there were none), the book and the host pipelines kept, and the mark
    /// now names this translator.
    Changed { freed: u64 },
    /// The flag is off, or `VICTORY_KEEP_OLD_SHADERS=1`: as before the check,
    /// the mark included.
    Off,
}

/// At a start, or at a standalone preload before it builds on the cache:
/// deletes another translator's translations, keeps the title's pipeline book,
/// and names `translator` in [`MARK`].
pub fn refresh(cache: &Path, translator: &str) -> io::Result<Refresh> {
    refresh_with(keep_book(), keep_old_shaders(), cache, translator)
}

/// [`refresh`], with the two switches told plainly (the tests).
fn refresh_with(
    keep_book: bool,
    keep_old_shaders: bool,
    cache: &Path,
    translator: &str,
) -> io::Result<Refresh> {
    if !keep_book || keep_old_shaders {
        return Ok(Refresh::Off);
    }
    let mark = cache.join(MARK);
    let named = std::fs::read_to_string(&mark).ok();
    if named.as_deref().map(str::trim) == Some(translator) {
        return Ok(Refresh::Same);
    }
    let freed = clear_translations(cache)?;
    std::fs::create_dir_all(cache)?;
    std::fs::write(&mark, translator)?;
    Ok(Refresh::Changed { freed })
}

/// Whether `VICTORY_KEEP_PIPELINE_BOOK=1` (read once a process).
pub fn keep_book() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| is_one(std::env::var_os(FLAG).as_deref()))
}

/// The title's pipeline book is there (what a preload makes host pipelines
/// from) but no host pipelines were made from it: an absent or empty
/// `host-pipelines.bin`, as after a cache cleared by hand. Without a book a
/// preload has nothing to make, and the title records one as it plays.
pub fn preload_needed(pipelines: &Path) -> bool {
    pipelines.join(BOOK).is_file() && !made_host_pipelines(pipelines)
}

/// `Some("1")`, not `Some("0")` or nothing: how the switches of this build
/// are read.
fn is_one(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| v == "1")
}

fn keep_old_shaders() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| is_one(std::env::var_os(KEEP_OLD).as_deref()))
}

/// Deletes the translations (`shaders/`) in `cache`, which the translator is
/// part of the key of; the book, the host pipeline library and everything
/// else stay. How many bytes they held.
fn clear_translations(cache: &Path) -> io::Result<u64> {
    let shaders = cache.join("shaders");
    if !shaders.is_dir() {
        return Ok(0);
    }
    let freed = dir_size(&shaders);
    std::fs::remove_dir_all(&shaders)?;
    Ok(freed)
}

/// Whether a whole library is there: `host-pipelines.bin`, or one a save left
/// in `host-pipelines.next` for the next start to rename over it. A staging
/// file does not count: `host-pipelines.tmp` while a save serialises, or a
/// `host-pipelines.bin.tmp-<pid>-<n>` a writer left.
fn made_host_pipelines(pipelines: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(pipelines) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        (name == "host-pipelines.bin" || name == "host-pipelines.next")
            && entry.metadata().is_ok_and(|m| m.len() > 0)
    })
}

fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cache in a folder of its own, removed when the test ends or fails.
    fn cache(name: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(&format!("victory-book-{name}-"))
            .tempdir()
            .unwrap()
    }

    fn put(cache: &Path, file: &str, bytes: usize) {
        let path = cache.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![0u8; bytes]).unwrap();
    }

    fn mark(cache: &Path) -> String {
        std::fs::read_to_string(cache.join(MARK)).unwrap()
    }

    /// [`refresh`] as a start or a preload with the flag on and no
    /// `VICTORY_KEEP_OLD_SHADERS`.
    fn refresh_on(cache: &Path, translator: &str) -> io::Result<Refresh> {
        refresh_with(true, false, cache, translator)
    }

    /// Everything the title's own code is in, as the pipeline book keeps it.
    const BOOK_FILES: [&str; 6] = [
        "pipelines/known-pipelines.bin",
        "pipelines/known-shaders.bin",
        "pipelines/early-pipelines.txt",
        "pipelines/slow-pipelines.txt",
        "pipelines/warm-done.txt",
        "pipelines/refused-pipelines.txt",
    ];

    #[test]
    fn the_first_start_marks_the_translator_and_keeps_what_is_there() {
        let dir = cache("first");
        let cache = dir.path();
        // A cache from before the check: no mark. Its translations go; the
        // book, the images and the records stay.
        put(&cache, "shaders/00/a.bin", 4);
        for file in BOOK_FILES {
            put(&cache, file, 9);
        }
        put(&cache, "images/title.dll", 7);
        assert_eq!(refresh_on(&cache, "new 1").unwrap(), Refresh::Changed { freed: 4 });
        assert_eq!(mark(&cache), "new 1");
        assert!(!cache.join("shaders").exists());
        for kept in BOOK_FILES {
            assert!(cache.join(kept).is_file(), "{kept} should be kept");
        }
        assert!(cache.join("images/title.dll").is_file());
    }

    #[test]
    fn a_translator_change_keeps_the_book_and_deletes_its_translations() {
        let dir = cache("change");
        let cache = dir.path();
        put(&cache, "shaders/00/a.bin", 4);
        put(&cache, "shaders/01/b.bin", 2);
        // The host pipeline library is a description-and-DXIL hash: an entry
        // of another translation is never loaded, and the one a change leaves
        // the same still serves the next start.
        for kept in [
            "pipelines/host-pipelines.bin",
            "pipelines/host-pipelines.next",
            "pipelines/host-pipelines.bin.tmp-12-0",
        ] {
            put(&cache, kept, 6);
        }
        for file in BOOK_FILES {
            put(&cache, file, 9);
        }
        put(&cache, "images/title.dll", 7);
        std::fs::write(cache.join(MARK), "old 1").unwrap();
        assert_eq!(
            refresh_on(&cache, "new 1").unwrap(),
            Refresh::Changed { freed: 4 + 2 }
        );
        assert_eq!(mark(&cache), "new 1");
        assert!(!cache.join("shaders").exists());
        for kept in [
            "pipelines/host-pipelines.bin",
            "pipelines/host-pipelines.next",
            "pipelines/host-pipelines.bin.tmp-12-0",
            "images/title.dll",
        ] {
            assert!(cache.join(kept).is_file(), "{kept} should be kept");
        }
        for kept in BOOK_FILES {
            assert!(cache.join(kept).is_file(), "{kept} should be kept");
        }
    }

    #[test]
    fn the_same_translator_is_left_alone() {
        let dir = cache("same");
        let cache = dir.path();
        put(&cache, "shaders/00/a.bin", 4);
        put(&cache, "pipelines/host-pipelines.bin", 6);
        put(&cache, "pipelines/known-pipelines.bin", 9);
        std::fs::write(cache.join(MARK), "new 1\n").unwrap();
        assert_eq!(refresh_on(&cache, "new 1").unwrap(), Refresh::Same);
        assert!(cache.join("shaders/00/a.bin").is_file());
        assert!(cache.join("pipelines/host-pipelines.bin").is_file());
        assert_eq!(mark(&cache), "new 1\n");
    }

    /// Gives a file its write bit back when it drops, an assert or not.
    struct Writable(std::path::PathBuf);

    impl Drop for Writable {
        fn drop(&mut self) {
            let Ok(metadata) = std::fs::metadata(&self.0) else { return };
            let mut permissions = metadata.permissions();
            // (This test's own file, not a folder's: `set_readonly(false)` is
            // what gives it back.)
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(&self.0, permissions);
        }
    }

    #[test]
    fn a_mark_that_cannot_be_written_leaves_the_old_one_to_try_again() {
        let dir = cache("unwritable");
        let cache = dir.path();
        put(&cache, "shaders/00/a.bin", 4);
        let mark = cache.join(MARK);
        std::fs::write(&mark, "old 1").unwrap();
        let mut permissions = std::fs::metadata(&mark).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&mark, permissions).unwrap();
        let _writable = Writable(mark.clone());
        // (Root writes a read-only file: nothing to test there.)
        if std::fs::OpenOptions::new().write(true).open(&mark).is_ok() {
            return;
        }
        assert!(refresh_on(&cache, "new 1").is_err());
        assert_eq!(std::fs::read_to_string(&mark).unwrap(), "old 1");
    }

    #[test]
    fn a_second_translator_change_keeps_the_book_again() {
        let dir = cache("twice");
        let cache = dir.path();
        for file in BOOK_FILES {
            put(&cache, file, 9);
        }
        std::fs::write(cache.join(MARK), "first 1").unwrap();
        put(&cache, "shaders/00/a.bin", 4);
        assert_eq!(refresh_on(&cache, "second 1").unwrap(), Refresh::Changed { freed: 4 });
        put(&cache, "shaders/00/b.bin", 5);
        put(&cache, "pipelines/host-pipelines.bin", 6);
        // Only the translations: the library made from them stays.
        assert_eq!(refresh_on(&cache, "third 1").unwrap(), Refresh::Changed { freed: 5 });
        assert_eq!(mark(&cache), "third 1");
        for kept in BOOK_FILES {
            assert!(
                cache.join(kept).is_file(),
                "{kept} should survive a second translator change"
            );
        }
        assert!(cache.join("pipelines/host-pipelines.bin").is_file());
    }

    #[test]
    fn only_the_book_present_is_kept_and_the_mark_written() {
        let dir = cache("book-only");
        let cache = dir.path();
        for file in BOOK_FILES {
            put(&cache, file, 9);
        }
        // No artifacts, no mark: nothing is deleted, the mark names this one.
        assert_eq!(refresh_on(&cache, "only 1").unwrap(), Refresh::Changed { freed: 0 });
        assert_eq!(mark(&cache), "only 1");
        for kept in BOOK_FILES {
            assert!(cache.join(kept).is_file());
        }
    }

    #[test]
    fn without_the_flag_nothing_is_deleted_and_nothing_is_marked() {
        let dir = cache("flag-off");
        let cache = dir.path();
        put(&cache, "shaders/00/a.bin", 4);
        put(&cache, "pipelines/host-pipelines.bin", 6);
        for file in BOOK_FILES {
            put(&cache, file, 9);
        }
        // The flag off, and `VICTORY_KEEP_OLD_SHADERS=1`: as before the check,
        // the cache is not read or written at all.
        for (keep_book, keep_old_shaders) in [(false, false), (true, true)] {
            assert_eq!(
                refresh_with(keep_book, keep_old_shaders, &cache, "new 1").unwrap(),
                Refresh::Off
            );
            assert!(cache.join("shaders/00/a.bin").is_file());
            assert!(cache.join("pipelines/host-pipelines.bin").is_file());
            assert!(!cache.join(MARK).exists());
        }
        // `1` and only `1` is on.
        assert!(is_one(Some(OsStr::new("1"))));
        assert!(!is_one(Some(OsStr::new("0"))));
        assert!(!is_one(Some(OsStr::new("yes"))));
        assert!(!is_one(None));
    }

    #[test]
    fn a_book_without_made_pipelines_is_preloaded() {
        let guard = cache("needs-pipelines");
        let dir = guard.path();
        // No book: nothing to make.
        assert!(!preload_needed(&dir));
        put(&dir, BOOK, 8);
        assert!(preload_needed(&dir));
        put(&dir, "host-pipelines.bin", 0);
        assert!(preload_needed(&dir));
        put(&dir, "host-pipelines.bin", 8);
        assert!(!preload_needed(&dir));
        // A whole library a save left beside the file it could not replace
        // counts as made: the next start renames it over.
        std::fs::remove_file(dir.join("host-pipelines.bin")).unwrap();
        put(&dir, "host-pipelines.next", 8);
        assert!(!preload_needed(&dir));
    }

    #[test]
    fn a_staging_file_is_not_a_made_library() {
        let guard = cache("staging");
        let dir = guard.path().join("pipelines");
        put(&dir, BOOK, 8);
        // A save's staging file, and one a writer left behind: neither is a
        // whole library, so a preload still has everything to make.
        put(&dir, "host-pipelines.tmp", 8);
        assert!(preload_needed(&dir));
        std::fs::remove_file(dir.join("host-pipelines.tmp")).unwrap();
        put(&dir, "host-pipelines.bin.tmp-4242-7", 8);
        assert!(preload_needed(&dir));
        // The library itself, once its rename completes, is one.
        std::fs::rename(
            dir.join("host-pipelines.bin.tmp-4242-7"),
            dir.join("host-pipelines.bin"),
        )
        .unwrap();
        assert!(!preload_needed(&dir));
    }
}
