//! Writes the host shader (the DXIL container, hashed as D3D12 expects) of
//! the programs of a pipeline book whose hash begins with one of the
//! 16-digit words of a list file: `<out dir>/<hash>.dxil`, to hand to a
//! compiler outside the title.
//!
//! ```text
//! cargo run --release -p victory-shader --example dump -- <known-shaders.bin> <hashes.txt> <out dir>
//! ```

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 3 {
        eprintln!("usage: dump <known-shaders.bin> <hashes.txt> <out dir>");
        std::process::exit(2);
    }
    let bytes = std::fs::read(&args[0]).unwrap_or_else(|e| panic!("{}: {e}", args[0]));
    let wanted: HashSet<String> = std::fs::read_to_string(&args[1])
        .unwrap_or_else(|e| panic!("{}: {e}", args[1]))
        .lines()
        .map(|line| line.trim().to_ascii_lowercase())
        .filter(|line| !line.is_empty())
        .collect();
    std::fs::create_dir_all(&args[2]).unwrap_or_else(|e| panic!("{}: {e}", args[2]));
    let mut chosen: Vec<(String, &[u8])> = Vec::new();
    let mut at = 0usize;
    while let Some(head) = bytes.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
        let Some(container) = bytes.get(at + 37..at + 37 + size) else { break };
        let hash: String = head[1..9].iter().map(|b| format!("{b:02x}")).collect();
        if wanted.contains(&hash) {
            chosen.push((hash, container));
        }
        at += 37 + size;
    }
    // As a run on the host does: the lanes of its waves (a card of 32 lanes
    // needs a wave64 program lowered), unless `DUMP_WAVE` says otherwise.
    let wave: u32 = std::env::var("DUMP_WAVE").ok().and_then(|v| v.parse().ok()).unwrap_or(32);
    victory_shader::emit::set_host_max_wave(wave);
    println!("host wave lanes: {wave}");
    let next = AtomicUsize::new(0);
    let missing = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..chosen.len().max(1) {
            s.spawn(|| {
                while let Some((hash, container)) = chosen.get(next.fetch_add(1, Relaxed)) {
                    // As a run does (`victory-gpu`'s shader cache): the wave policies
                    // of this program's hash apply.
                    match victory_shader::emit::with_shader(hash, || victory_shader::emit::translate(container)) {
                        Ok(h) => {
                            let path = format!("{}/{}.dxil", args[2], hash);
                            std::fs::write(&path, &h.dxil).unwrap_or_else(|e| panic!("{path}: {e}"));
                            println!(
                                "{hash}: {} bytes of DXIL container; stage {:?}; user data {} dwords; root CBV {:?}, SRV {:?}, UAV {:?}",
                                h.dxil.len(),
                                h.stage,
                                h.user_data_dwords(),
                                h.root_cbvs,
                                h.root_srvs,
                                h.root_uavs
                            );
                        }
                        Err(e) => {
                            missing.fetch_add(1, Relaxed);
                            println!("{hash}: does not translate: {e}");
                        }
                    }
                }
            });
        }
    });
    let _ = missing;
}
