//! Translate every program of a pipeline book's `known-shaders.bin` the way a
//! run of the title translates them (the profile's forms, the folded wave64
//! form forced by name), and print per program: the DXIL size and hash, the
//! stage, and the census of what the module costs (instructions by kind,
//! barriers, blocks). For comparing the clean-up's passes over the corpus.
//!
//! ```text
//! . scripts/wine-city-proton.sh env
//! VICTORY_SHADER_OPT=1087 cargo run --release -p victory-shader --example opt_corpus -- \
//!     <known-shaders.bin> all > /tmp/opt-1087.txt
//! ```
//!
//! The switches are read once per process (`OnceLock`), so run it once per
//! form.

use std::collections::HashSet;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 {
        eprintln!("usage: opt_corpus <known-shaders.bin> <hash,hash,...|all>");
        std::process::exit(2);
    }
    // A profile that already names these (`scripts/wine-city-proton.sh env`)
    // is the run's own environment and wins.
    let set_default = |name: &str, value: &str| unsafe {
        if std::env::var_os(name).is_none() {
            std::env::set_var(name, value);
        }
    };
    // These defaults are the laboratory corpus's (the shader names are the
    // title's), not a general setting: an unset variable is filled in only so
    // that a bare run sees the same forms the profile's run saw.
    set_default("VICTORY_WAVE_FOLDED", "1");
    set_default(
        "VICTORY_WAVE_FOLDED_FORCE",
        "CS_TransmissionVolumetrics,CS_GenerateShadowMasks",
    );
    set_default("VICTORY_WAVE_PAIRS", "1");
    set_default("VICTORY_SHADER_CENSUS", "1");
    let all = args[1].trim() == "all";
    let bytes = std::fs::read(&args[0]).unwrap_or_else(|e| panic!("{}: {e}", args[0]));
    let wanted: HashSet<String> = if all {
        HashSet::new()
    } else {
        args[1]
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let mut chosen: Vec<(String, &[u8])> = Vec::new();
    let mut at = 0usize;
    while let Some(head) = bytes.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
        let Some(container) = bytes.get(at + 37..at + 37 + size) else {
            break;
        };
        let hash: String = head[1..9].iter().map(|b| format!("{b:02x}")).collect();
        if all || wanted.contains(&hash) {
            chosen.push((hash, container));
        }
        at += 37 + size;
    }
    victory_shader::emit::set_host_max_wave(32);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let lock = std::sync::Mutex::new(());
    let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
    let started = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let k = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((hash, container)) = chosen.get(k) else {
                        break;
                    };
                    let line = match victory_shader::emit::with_shader(hash, || {
                        victory_shader::emit::translate(container)
                    }) {
                        Ok(h) => {
                            let fnv = h.dxil.iter().fold(0xcbf29ce484222325u64, |a, &b| {
                                (a ^ u64::from(b)).wrapping_mul(0x100000001b3)
                            });
                            let mut line =
                                format!("{hash} ok {} {fnv:016x} {:?}", h.dxil.len(), h.stage);
                            if let Some(c) = victory_shader::emit::census::take(&h.dxil) {
                                let field = |name: &str| {
                                    let at = victory_shader::emit::census::KINDS
                                        .iter()
                                        .position(|k| *k == name)
                                        .expect("a kind");
                                    c.counts[at]
                                };
                                line.push_str(&format!(
                                    " total={} barrier={} lds_load={} lds_store={} blocks={}",
                                    c.counts[0],
                                    field("barrier"),
                                    field("lds_load"),
                                    field("lds_store"),
                                    field("blocks")
                                ));
                            }
                            line
                        }
                        Err(e) => format!("{hash} failed: {e}"),
                    };
                    let _guard = lock.lock().unwrap();
                    println!("{line}");
                }
            });
        }
    });
    let secs = started.elapsed().as_secs_f64();
    if !all && chosen.len() != wanted.len() {
        println!(
            "{} of the wanted hashes were not in the book",
            wanted.len() - chosen.len()
        );
    }
    eprintln!("{} programs in {secs:.2} s", chosen.len());
}
