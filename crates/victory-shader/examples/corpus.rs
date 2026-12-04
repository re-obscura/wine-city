//! What the title's programs name in their descriptor tables and what the
//! translator makes of them, counted offline: no device, no cache read or
//! written. The programs come from a pipeline book's `known-shaders.bin`
//! (`[stage][hash 32][size u32][container]…`, as `victory-gpu`'s
//! `pipeline::known` walks it): all of them, or those whose hash begins with
//! one of the 16-digit words of a list file.
//!
//! ```text
//! cargo run --release -p victory-shader --example corpus -- <known-shaders.bin> [hashes.txt] [known-pipelines.bin]
//! ```
//!
//! With a pipeline book too (`known-pipelines.bin`): which pipelines hold a
//! program with a constant table of its own, as `pipeline <number> <largest>
//! <all>` lines.
//!
//! `VICTORY_TABLE_CBV_SRV` is read as a run reads it: the same list twice,
//! once without it and once with `=1`, shows what the promotion covers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use victory_shader::ShaderError;
use victory_shader::emit;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.len() > 3 {
        eprintln!("usage: corpus <known-shaders.bin> [hashes.txt] [known-pipelines.bin]");
        std::process::exit(2);
    }
    let bytes = std::fs::read(&args[0]).unwrap_or_else(|e| panic!("{}: {e}", args[0]));
    let wanted: Option<HashSet<String>> = args.get(1).filter(|p| !p.is_empty()).map(|path| {
        std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("{path}: {e}"))
            .lines()
            .map(|line| line.trim().to_ascii_lowercase())
            .filter(|line| !line.is_empty())
            .collect()
    });
    let mut programs: Vec<(String, &[u8])> = Vec::new();
    let (mut at, mut listed) = (0usize, 0usize);
    while let Some(head) = bytes.get(at..at + 37) {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]) as usize;
        let Some(container) = bytes.get(at + 37..at + 37 + size) else { break };
        let hash: String = head[1..9].iter().map(|b| format!("{b:02x}")).collect();
        listed += 1;
        if wanted.as_ref().is_none_or(|w| w.contains(&hash)) {
            programs.push((hash, container));
        }
        at += 37 + size;
    }
    let missing = wanted.as_ref().map_or(0, |w| w.len().saturating_sub(programs.len()));
    let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
    println!(
        "{}: {} shaders listed, {} chosen ({missing} of the list not found){}, {jobs} threads",
        args[0],
        listed,
        programs.len(),
        if at != bytes.len() { format!(", {} bytes past the last whole one", bytes.len() - at) } else { String::new() },
    );

    let next = AtomicUsize::new(0);
    let errors = Mutex::new(Vec::<(String, String)>::new());
    // Each program's constant table, by the first 8 bytes of its hash.
    let tables = std::sync::Arc::new(Mutex::new(HashMap::<[u8; 8], u64>::new()));
    let began = std::time::Instant::now();
    std::thread::scope(|s| {
        for _ in 0..jobs.min(programs.len()).max(1) {
            s.spawn(|| {
                let mine = std::sync::Arc::new(Mutex::new([0u8; 8]));
                let (for_note, into) = (mine.clone(), tables.clone());
                emit::note_code_tables(move |bytes| {
                    into.lock().unwrap().insert(*for_note.lock().unwrap(), bytes);
                });
                while let Some((hash, container)) = programs.get(next.fetch_add(1, Relaxed)) {
                    {
                        let mut mine = mine.lock().unwrap();
                        for (i, b) in mine.iter_mut().enumerate() {
                            *b = u8::from_str_radix(&hash[i * 2..i * 2 + 2], 16).unwrap_or(0);
                        }
                    }
                    if let Err(e) = emit::translate(container) {
                        errors.lock().unwrap().push((hash.clone(), kind(&e)));
                    }
                }
            });
        }
    });
    let errors = errors.into_inner().unwrap();
    if wanted.is_some() {
        let tables = tables.lock().unwrap();
        let mut named: Vec<(String, u64)> = tables.iter().filter(|(_, b)| **b > 0).map(|(h, b)| (h.iter().map(|x| format!("{x:02x}")).collect(), *b)).collect();
        named.sort();
        for (hash, bytes) in named {
            println!("table {hash} {bytes}");
        }
    }
    println!(
        "{} translated, {} not; {:.1} s",
        programs.len() - errors.len(),
        errors.len(),
        began.elapsed().as_secs_f64()
    );

    let c = emit::corpus();
    let l = emit::promotion_loads();
    let mib = |n: u64| (n as f64 / 1048576.0).to_string();
    println!("\ncorpus ({})", if emit::table_cbv_srv() { "VICTORY_TABLE_CBV_SRV=1" } else { "promotion off" });
    println!("  programs: {}", c[0]);
    println!(
        "  table entries named: SRV {}, sampler {}, CBV {}, UAV {}; {} tables; {} slots up to the farthest register of each = {:.2} per program ({:.2} per table); {} programs without a table",
        c[1], c[2], c[3], c[4], c[15], c[14], c[14] as f64 / c[0].max(1) as f64, c[14] as f64 / c[15].max(1) as f64, c[22]
    );
    println!(
        "  descriptor loads at a fixed address: {} in {} programs ({:.2} per program with them)",
        c[8], c[9], c[8] as f64 / c[9].max(1) as f64
    );
    println!(
        "  descriptor sites at a computed address: {} in {} programs; built around an address: {}; fetched by the lanes: {}",
        c[10], c[11], c[12], c[13]
    );
    println!(
        "  constant buffers as root SRVs: {} programs, {} entries ({} read as a descriptor too); programs naming a table CBV: {}, with every CBV read as a root SRV: {}",
        c[5], c[6], c[7], c[19], c[20]
    );
    println!(
        "  loads: {} taken as a root SRV, {} left to the descriptor, {} of a table's constant buffer through its descriptor ({} marked)",
        l[0], l[1], l[2], l[3]
    );
    println!(
        "  constant tables of the programs' own: {} programs, {} MiB in all, the largest {} KiB ({} read from the root SRV)",
        c[16], mib(c[17]), c[18] / 1024, c[23]
    );

    println!("\nby stage:   programs  tables  slots   SRV  sampler  CBV  UAV  rootCBV rootSRV rootUAV  indexed  fixed");
    let names = ["ls", "hs", "es", "gs", "vs", "ps", "mesh", "cs"];
    for (s, row) in emit::corpus_stages().into_iter().enumerate() {
        if row[0] > 0 {
            println!(
                "  {:8}  {:8}  {:6}  {:5}  {:4}  {:7}  {:4}  {:4}  {:7} {:7} {:7}  {:6}  {:5}",
                names[s], row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[7], row[8], row[9], row[10], row[11]
            );
        }
    }

    let hist = emit::corpus_slots();
    println!("\nslots the host copies for a program's tables:");
    let mut bucket: BTreeMap<u32, u64> = BTreeMap::new();
    for (slots, n) in hist.into_iter().enumerate() {
        if n > 0 && slots > 0 {
            *bucket.entry(if slots >= 64 { u32::MAX } else { 1 << slots.ilog2() }).or_default() += n;
        }
    }
    for (slots, n) in bucket {
        let name = match slots {
            u32::MAX => "64 or more".to_string(),
            1 => "1".to_string(),
            s => format!("{s}..{}", s * 2 - 1),
        };
        println!("  {:10} {:7} {:5.1} %", name, n, 100.0 * n as f64 / c[0].max(1) as f64);
    }

    // With a pipeline book (`known-pipelines.bin`: `[size u32][key 16][count
    // u8][stage u8, hash 32]…`): which pipelines hold a program with a table.
    if let Some(path) = args.get(2) {
        let book = std::fs::read(path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let tables = tables.lock().unwrap();
        let (mut listed, mut with, mut at, mut n) = (0usize, 0usize, 0usize, 0usize);
        println!("\npipelines with a program that has a constant table (number, largest table in bytes, all its tables):");
        while let Some(head) = book.get(at..at + 4) {
            let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let Some(entry) = book.get(at + 4..at + 4 + size) else { break };
            listed += 1;
            let mut rest = entry.get(16..).unwrap_or_default();
            if let Some((&count, after)) = rest.split_first() {
                rest = after;
                let (mut max, mut sum) = (0u64, 0u64);
                for _ in 0..count {
                    let Some((head, after)) = rest.split_first_chunk::<33>() else { break };
                    rest = after;
                    let key: &[u8; 8] = head[1..9].try_into().unwrap();
                    if let Some(bytes) = tables.get(key) {
                        max = max.max(*bytes);
                        sum += *bytes;
                    }
                }
                if max > 0 {
                    with += 1;
                    println!("pipeline {n} {max} {sum}");
                }
            }
            (at, n) = (at + 4 + size, n + 1);
        }
        println!("{listed} pipelines listed, {with} with a constant table");
    }

    let mut why: BTreeMap<String, usize> = BTreeMap::new();
    for (_, kind) in &errors {
        *why.entry(kind.clone()).or_default() += 1;
    }
    if !errors.is_empty() {
        println!("\nnot translated:");
        for (kind, n) in why {
            println!("  {n:6}  {kind}");
        }
        for (hash, kind) in errors.iter().take(8) {
            println!("           {hash}  {kind}");
        }
    }
}

/// How an error names itself.
fn kind(e: &ShaderError) -> String {
    match e {
        ShaderError::NotDxbc => "not a DXBC container".into(),
        ShaderError::Malformed(what) => format!("malformed: {what}"),
        ShaderError::Isa { reason, .. } => format!("code: {reason}"),
        ShaderError::Unsupported { what, .. } => format!("not supported: {what}"),
    }
}
