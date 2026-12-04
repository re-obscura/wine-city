//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use victory_pipeline::{Cache, Converter};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// Shaders translated with a table constant buffer reading as a root SRV
/// (`VICTORY_TABLE_CBV_SRV=1`), and the entries of such in all of them.
/// (Per translation, so per distinct shader, not per frame.)
static PROMOTED_SHADERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PROMOTED_ENTRIES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn promoted_counts() -> (u64, u64) {
    (
        PROMOTED_SHADERS.load(Ordering::Relaxed),
        PROMOTED_ENTRIES.load(Ordering::Relaxed),
    )
}

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(translator());
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    *hash.finalize().as_bytes()
}

/// The translator and the settings it runs with, without what it was told of
/// the host. Part of every translation's key, and what a cache's
/// `translator.txt` names (`victory-core`'s `cache_book`): a change of the
/// card alone keeps the title's pipeline book. Asks nothing of the device, so
/// a start may ask it before the device exists.
fn translator() -> &'static [u8] {
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("VICTORY_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // And so is reading a table's constant buffer as a root SRV: its
        // DXIL differs, so a run with `VICTORY_TABLE_CBV_SRV` must not be
        // served the other form. (Keyed rather than bypassed: a bypass
        // re-translated every program on every run and ran the process out
        // of memory before the world came up.)
        bytes.push(u8::from(victory_shader::emit::table_cbv_srv()));
        // So are the switches that pick the form of a wave64 program:
        // without them here a run with `VICTORY_WAVE_WIDE=0` was
        // served the translations an earlier run of the same
        // executable had cached with the switch unset.
        for name in [
            "VICTORY_WAVE_WIDE",
            "VICTORY_WAVE_WIDE_ONLY",
            "VICTORY_WAVE_DEEP_SKIPS",
            "VICTORY_WAVE_OWN_BITS",
            "VICTORY_WAVE_LOCAL",
            "VICTORY_LANE_SPLIT",
            "VICTORY_F16_NEAREST",
            "VICTORY_HELPER_OWN",
            "VICTORY_FIRSTLANE_OWN",
            "VICTORY_FIRST_HALF",
            "VICTORY_STRICT_JOINS",
            "VICTORY_MESH_OUTPUT_STRICT",
            "VICTORY_BVH_FENCES",
            "VICTORY_BVH_BOUNDS",
            "VICTORY_CODE_TABLE_SRV",
        ] {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(b'=');
            if let Some(value) = std::env::var_os(name) {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // The loop marker (`VICTORY_LOOP_MARK`): only a diagnostics build
        // reads it, and only then does it change a translation, so a release
        // run's key stays the one it was (its entries keep hitting).
        #[cfg(feature = "diagnostics")]
        {
            bytes.extend_from_slice(b"VICTORY_LOOP_MARK=");
            if let Some(value) = std::env::var_os("VICTORY_LOOP_MARK") {
                bytes.extend_from_slice(value.as_encoded_bytes());
            }
            bytes.push(0);
        }
        // The defrag translation and LDS flag-region lowering are both
        // enabled unless their switch is exactly "0".
        for name in ["VICTORY_DEFRAG", "VICTORY_LDS_FLAGS"] {
            bytes.push(u8::from(std::env::var_os(name).is_none_or(|v| v != "0")));
        }
        // A block that branches back into two loop headers gets a ladder block
        // (`VICTORY_SINGLE_BACKEDGE=1`): its DXIL differs, so a run with the
        // switch must not be served the form without it.
        bytes.extend_from_slice(b"VICTORY_SINGLE_BACKEDGE=");
        bytes.push(u8::from(victory_shader::emit::single_backedge()));
        bytes.push(0);
        // Joins of lane masks are read in folded programs (`VICTORY_FOLDED_MASK_JOINS=1`):
        // their DXIL differs, so a run with the switch must not be served the other form.
        bytes.extend_from_slice(b"VICTORY_FOLDED_MASK_JOINS=");
        bytes.push(u8::from(victory_shader::emit::folded_mask_joins()));
        bytes.push(0);
        // The paired Wave64 policy (`VICTORY_WAVE_PAIRS=1`) changes the form of
        // the programs it names, so it is part of the key when it is on – and
        // only then, so translations cached without it are still served.
        if victory_shader::emit::wave_pairs() {
            bytes.extend_from_slice(b"VICTORY_WAVE_PAIRS=1\0");
            if let Some(value) = std::env::var_os("VICTORY_WAVE_PAIRS_ONLY") {
                bytes.extend_from_slice(b"VICTORY_WAVE_PAIRS_ONLY=");
                bytes.extend_from_slice(value.as_encoded_bytes());
                bytes.push(0);
            }
        }
        // The folded Wave64 policy (`VICTORY_WAVE_FOLDED=1`) changes the form of
        // the programs it takes, so it is part of the key when it is on – and
        // only then, so translations cached without it keep their key. The
        // thread-id counter goes with it (`VICTORY_THREAD_TICKET`).
        if victory_shader::fold::enabled() {
            bytes.extend_from_slice(b"VICTORY_WAVE_FOLDED=1\0");
            for name in ["VICTORY_WAVE_FOLDED_ONLY", "VICTORY_WAVE_FOLDED_SKIP"] {
                bytes.extend_from_slice(name.as_bytes());
                bytes.push(b'=');
                if let Some(value) = std::env::var_os(name) {
                    bytes.extend_from_slice(value.as_encoded_bytes());
                }
                bytes.push(0);
            }
            // The forced list (`VICTORY_WAVE_FOLDED_FORCE`) changes a program's
            // form even where the wave32 forms would take it: part of the key
            // only when it names something, so a run without it keeps its key.
            if let Some(value) = std::env::var_os("VICTORY_WAVE_FOLDED_FORCE").filter(|v| !v.is_empty()) {
                bytes.extend_from_slice(b"VICTORY_WAVE_FOLDED_FORCE=");
                bytes.extend_from_slice(value.as_encoded_bytes());
                bytes.push(0);
            }
            bytes.push(u8::from(victory_shader::emit::thread_ticket()));
        } else if let Some(value) = std::env::var_os("VICTORY_THREAD_TICKET") {
            // asked for without folding: its own key too
            bytes.extend_from_slice(b"VICTORY_THREAD_TICKET=");
            bytes.extend_from_slice(value.as_encoded_bytes());
            bytes.push(0);
            bytes.push(u8::from(victory_shader::emit::thread_ticket()));
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // Renderer port 5 (`VICTORY_PORT_CBV=1`): constant buffers read as raw
        // bytes. Only when on, so the translations cached without it keep
        // their key.
        if victory_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"VICTORY_PORT_CBV=1");
        }
        // Mesh draws launched by the card (`crate::launch`): the translated
        // mesh shaders declare the payload its amplification stage writes
        // (`victory_shader::emit::shader::mesh_payload_bytes`). Only when on,
        // so the translations cached without it keep their key.
        if crate::launch::on() {
            bytes.extend_from_slice(b"VICTORY_MESH_LAUNCH=1");
        }
        // A batch (`VICTORY_MESH_BATCH=1`) changes what a translated mesh
        // shader reads: its user data comes from the amplification stage's
        // payload, not its root `b0`, and its root views are biased by the
        // whole copy. Only when on, so the translations cached without it
        // keep their key; a batch that shared the key above would run the
        // stage over shaders that read `b0` (the picture of the first wave:
        // one draw's constants for every draw of the run).
        //
        // The number is an epoch: `=2` after the payload detector was
        // replaced by the translator's structural flag
        // (`HostShader::batch_payload`, `pipeline/host.rs`): a batch's
        // translation is recognisable from the entry itself instead of a
        // byte scan that found no shader. Entries written under `=1` were
        // made while a batch's pipelines ran without the stage; they are not
        // served to it.
        if crate::launch::batch() {
            bytes.extend_from_slice(b"VICTORY_MESH_BATCH=2");
        }
        bytes
    })
}

/// The translator and its settings, as a name for a cache's `translator.txt`
/// (`victory-core`'s `cache_book`): the mark a start checks before it deletes
/// what another translator made. Not the full key of `translation`, which
/// holds what the translator is told of the card.
pub fn translator_id() -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(translator());
    hash.finalize().to_hex()[..16].to_owned()
}

/// The fingerprint for this host and the current translator.
pub(crate) fn translation() -> [u8; 32] {
    // The view heap's null slot differs by host GPU. Probe it before
    // reading the host settings, so a cached shader has the right clamp.
    crate::descriptor::host::probe_view_limit();
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn prewarm(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    let translate = |c: &[u8]| {
        // Not in the translations on disk: up to half a second here.
        #[cfg(windows)]
        crate::pipeline::translation_begins();
        let hash = blake3::hash(c).to_hex();
        victory_shader::emit::with_shader(&hash[..16], || victory_shader::emit::translate(c))
            .inspect(|shader| {
                if !shader.table_cbv_srvs.is_empty() {
                    PROMOTED_SHADERS.fetch_add(1, Ordering::Relaxed);
                    PROMOTED_ENTRIES
                        .fetch_add(shader.table_cbv_srvs.len() as u64, Ordering::Relaxed);
                }
            })
            .map_err(|e| e.to_string())
    };
    match CACHE.get() {
        Some(cache) => cached(cache, &translation(), container, translate),
        None => translate(container),
    }
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out. `ran` tells a miss from a hit.
struct Translate<F> {
    translate: F,
    ran: AtomicBool,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.ran.store(true, Ordering::Relaxed);
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        Ok(encode(&shader))
    }
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let input = [&build[..], container].concat();
    let converter = Translate {
        translate,
        ran: AtomicBool::new(false),
    };
    for _ in 0..2 {
        let path = cache
            .get_or_convert(&converter, &input)
            .map_err(|e| format!("{e:#}"))?;
        if let Some(shader) = std::fs::read(&path).ok().and_then(|b| decode(&b)) {
            let (counter, what) = if converter.ran.load(Ordering::Relaxed) {
                (&MISSES, "translated and cached")
            } else {
                (&HITS, "from the cache")
            };
            counter.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader {what}");
            return Ok(shader);
        }
        tracing::debug!(path = %path.display(), "unreadable shader cache entry; translating again");
        let _ = std::fs::remove_file(&path);
    }
    MISSES.fetch_add(1, Ordering::Relaxed);
    (converter.translate)(container)
}

const MAGIC: &[u8; 4] = b"VSH1";
/// The word a batch translation's record carries before its constant table
/// and payload flag: a code-table length can never be this (4 GiB of dwords),
/// so it tells the flagged form from the older, table-only tail.
const BATCH_ENTRY: u32 = u32::MAX;
/// The word a marked translation's record carries before its loop sites, for
/// the same reason: no table length, and no batch flag, is this.
const LOOP_ENTRY: u32 = u32::MAX - 1;
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    // The table constant buffers read as root SRVs, and whether each is read
    // as a descriptor as well (a bit of its offset,
    // `victory_shader::emit::TABLE_CBV_DESCRIPTOR`). A record written before
    // the list was kept ends after the indexed views.
    word(&mut out, s.table_cbv_srvs.len() as u32);
    for &(slot, offset) in &s.table_cbv_srvs {
        word(&mut out, u32::from(slot));
        word(&mut out, offset);
    }
    // A batch translation's record carries its payload flag after the
    // constant table, under a sentinel no code-table length can be (a table
    // is far under 4 GiB). A single-path or other entry is written exactly
    // as before, byte for byte: its constant table is optional and ends the
    // record, and the flag is simply absent (false). The sentinel is what
    // tells the two apart: the table's length itself cannot.
    if s.batch_payload {
        word(&mut out, BATCH_ENTRY);
        word(&mut out, s.code_table.len() as u32);
        for &v in &s.code_table {
            word(&mut out, v);
        }
        word(&mut out, 1);
    } else if !s.code_table.is_empty() {
        // Last, and only when there is one: entries written before the
        // constant table's root SRV form still read.
        word(&mut out, s.code_table.len() as u32);
        for &v in &s.code_table {
            word(&mut out, v);
        }
    }
    // The loop marker's sites (`VICTORY_LOOP_MARK`), last and only when the
    // translation has them: an entry marked with no loop, or a run without
    // the switch, is written exactly as before.
    if !s.loop_sites.is_empty() {
        word(&mut out, LOOP_ENTRY);
        word(&mut out, s.loop_sites.len() as u32);
        for site in &s.loop_sites {
            word(&mut out, site.site);
            word(&mut out, site.offset);
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.word()? as usize;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.word()? as usize;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.word()? as usize;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.word()? as usize;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    // A record written before the list was kept ends here.
    let mut table_cbv_srvs = Vec::new();
    if !r.0.is_empty() {
        let n = r.word()? as usize;
        table_cbv_srvs = Vec::with_capacity(n.min(256));
        for _ in 0..n {
            table_cbv_srvs.push((u8::try_from(r.word()?).ok()?, r.word()?));
        }
    } else if victory_shader::emit::table_cbv_srv() {
        // Written with the switch on by a build that kept no list: its
        // program reads a root SRV, and handed back without the list the
        // host would bind none there (the title crashed within minutes).
        return None;
    }
    // The constant table and the batch's payload flag, if the record has
    // them. A batch entry starts with `BATCH_ENTRY` (no table length can be
    // that), then the table's length (possibly 0) and words, then the flag;
    // an older or single-path entry starts with the table's length when it
    // has one, and ends here when it does not (the single path).
    let mut code_table = Vec::new();
    let mut batch_payload = false;
    let next = r
        .0
        .get(..4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")));
    if next == Some(BATCH_ENTRY) {
        r.take(4)?;
        let n = r.word()? as usize;
        code_table = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            code_table.push(r.word()?);
        }
        batch_payload = r.word()? != 0;
    } else if !r.0.is_empty() && next != Some(LOOP_ENTRY) {
        // A record written before the flag: the word is the table's length.
        // (A marked translation with no table starts with its loop sites.)
        let n = r.word()? as usize;
        code_table = Vec::with_capacity(n.min(1 << 16));
        for _ in 0..n {
            code_table.push(r.word()?);
        }
    }
    // The loop marker's sites (`VICTORY_LOOP_MARK`), after everything else
    // and only in a marked translation.
    let mut loop_sites = Vec::new();
    let next = r
        .0
        .get(..4)
        .map(|w| u32::from_le_bytes(w.try_into().expect("four bytes")));
    if next == Some(LOOP_ENTRY) {
        r.take(4)?;
        let n = r.word()? as usize;
        if n > 1 << 16 {
            return None;
        }
        loop_sites = Vec::with_capacity(n);
        for _ in 0..n {
            loop_sites.push(victory_shader::emit::LoopSite {
                site: r.word()?,
                offset: r.word()?,
            });
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        batch_payload,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        table_cbv_srvs,
        root_indexed_views,
        code_table,
        loop_sites,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            loop_sites: Vec::new(),
            table_cbv_srvs: Vec::new(),
            batch_payload: false,
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            code_table: vec![7, 0xdead_beef],
        }
    }

    #[test]
    fn defrag_and_lds_modes_have_distinct_keys() {
        const RESULT: &str = "VICTORY_TEST_SHADER_FINGERPRINT_FILE";
        if let Some(path) = std::env::var_os(RESULT) {
            // Every child starts with the same unprobed host settings.
            std::fs::write(path, build()).unwrap();
            return;
        }

        // Settings are cached for the lifetime of the process.
        let key = |defrag: Option<&str>, lds: Option<&str>| -> [u8; 32] {
            let path = tempfile::NamedTempFile::new().unwrap().into_temp_path();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args([
                "--exact",
                "shader_cache::tests::defrag_and_lds_modes_have_distinct_keys",
            ]);
            child.env(RESULT, path.as_os_str());
            for (name, value) in [("VICTORY_DEFRAG", defrag), ("VICTORY_LDS_FLAGS", lds)] {
                match value {
                    Some(v) => child.env(name, v),
                    None => child.env_remove(name),
                };
            }
            assert!(child.status().unwrap().success());
            std::fs::read(path).unwrap().try_into().unwrap()
        };

        let on = key(None, None);
        let modes = [
            on,
            key(Some("0"), None),
            key(None, Some("0")),
            key(Some("0"), Some("0")),
        ];
        assert_eq!(std::collections::HashSet::from(modes).len(), 4);
        assert_eq!(key(Some("1"), Some("1")), on);
        assert_eq!(key(Some(""), Some("00")), on);
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }

    #[test]
    fn an_entry_written_before_the_constant_table_still_reads() {
        // The table is written last and only when there is one: an entry of
        // a shader without it is the record older builds wrote.
        let mut old = shader();
        old.code_table.clear();
        let bytes = encode(&old);
        assert_eq!(decode(&bytes), Some(old.clone()));
        assert!(encode(&shader()).len() > bytes.len(), "the table is in the entry");
        // Whatever follows the record is not the table's.
        assert_eq!(decode(&[bytes.as_slice(), &[1, 2, 3]].concat()), None);
    }

    /// The batch's payload flag survives the cache, with or without a
    /// constant table; a single-path entry is still the record older builds
    /// wrote (no sentinel, no flag) and decodes as the single path, so a
    /// stale batch translation is never mistaken for one that reads the
    /// payload.
    #[test]
    fn the_batch_payload_flag_round_trips_and_single_entries_stay_unchanged() {
        let mut batch = shader();
        batch.batch_payload = true;
        assert_eq!(decode(&encode(&batch)), Some(batch.clone()));
        // A batch entry with no constant table: the sentinel keeps its flag
        // from reading as a table length.
        batch.code_table.clear();
        assert_eq!(decode(&encode(&batch)), Some(batch));
        // A single-path entry has neither sentinel nor flag.
        let single = encode(&shader());
        assert!(
            decode(&single).is_some_and(|s| !s.batch_payload),
            "a single-path entry decodes as the single path"
        );
        let mut old = shader();
        old.code_table.clear();
        let old = encode(&old);
        assert!(old.len() < single.len(), "no sentinel, no table: the old record");
        assert_eq!(decode(&old).map(|s| s.batch_payload), Some(false));
    }

    /// The loop marker's sites (`VICTORY_LOOP_MARK`) survive the cache: with
    /// and without a constant table, and after the batch's flag. An entry of
    /// a run without the switch stays the record older builds wrote.
    #[test]
    fn the_loop_markers_sites_round_trip() {
        let mut marked = shader();
        marked.loop_sites = vec![
            victory_shader::emit::LoopSite {
                site: 0,
                offset: 0x1f4,
            },
            victory_shader::emit::LoopSite {
                site: 1,
                offset: 0x2a8,
            },
        ];
        assert_eq!(decode(&encode(&marked)), Some(marked.clone()));
        // No constant table: the sites' sentinel keeps them from reading as
        // a table length.
        marked.code_table.clear();
        assert_eq!(decode(&encode(&marked)), Some(marked.clone()));
        // After the batch's flag too.
        marked.batch_payload = true;
        assert_eq!(decode(&encode(&marked)), Some(marked.clone()));
        // A translation without the marker is written as before.
        assert!(encode(&shader()).len() < encode(&marked).len());
        assert_eq!(decode(&encode(&shader())).map(|s| s.loop_sites), Some(Vec::new()));
    }
}
