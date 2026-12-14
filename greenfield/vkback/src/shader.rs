//! Console container -> victory-shader (translate-dir, native) -> DXIL ->
//! dxil-spirv (dxil-probe, the heap-lowering interface of greenfield/shaders).
//! Results are kept by container hash in the translator key's database (shaderdb.rs: one SQLite
//! file per `cache_folder` key, in the shader store), not as files: no run folder holds a cache.
//!
//! **Live, the renderer reads no file** (hard rule, user 2026-11-28). It asks [`Mem`], tables in
//! memory that the translation threads fill: `Tools::ready` (a translated shader's interface),
//! `Tools::container_written`, `Tools::rect_ready`. What is not there yet is a job on the
//! translation threads (xlate.rs): `Tools::obtain` reads the database or translates,
//! `Tools::rect_gs` likewise. A pipeline's maker reads its SPIR-V on its own thread
//! (`Tools::code`), as it read the cache file before. Writes go to the writer thread
//! (`shaderdb::Writer`); what a run still needs of an unwritten row stays in `Mem` until the row
//! is committed. shaderdb.rs names the thread of every database access.
use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug)]
pub struct UserWord {
    pub index: u32,
    pub slot: u32,
    /// 0 constants, 1 descriptor, 2 table, 3 immediate sampler, 4 res heap, 5 sampler heap, 6+ other (code - 6).
    pub root: u32,
    pub dword: u32,
}

#[derive(Clone, Debug)]
pub struct Translated {
    pub spirv: Vec<u32>,
    pub stage: String,
    pub user_words: Vec<UserWord>,
    pub user_dwords: u32,
    /// Root descriptors in push order: (class 'c'/'s'/'u', slot).
    pub roots: Vec<(char, u32)>,
    pub static_samplers: u32,
    pub samplers: Vec<SamplerDesc>,
    /// Word offset of this stage's push block (pixel shaders sit above the vertex/mesh block).
    pub push_base: u32,
    /// A compute program's group size (translate-dir's meta `threads`), for dispatches counted
    /// in threads; `None` from a cache made before translate-dir wrote it.
    pub threads: Option<[u32; 3]>,
    /// The wave sizes dxil-spirv reads from the DXIL (`Waves`); `None` from a cache made before
    /// vkback kept them in the meta.
    pub waves: Option<Waves>,
    /// A vertex shader's input signature, from its container (`fmt::input_signature`: semantic
    /// name, index, register, system value), for the pipeline's vertex input. Kept in the meta
    /// (`vs_inputs`) when the shader is translated, so the renderer needs no container.
    pub inputs: Option<Vec<(String, u32, u32, u32)>>,
    /// Why lane branches the console runs for every lane stayed per lane in this translation
    /// (translate-dir's meta `kept_per_lane`, victory-shader `HostShader::kept_per_lane`): counted
    /// when a pipeline is made with it (lib.rs, rule 32).
    pub kept_per_lane: Option<String>,
}

/// A program's wave sizes as dxil-spirv reports them (dxil-probe's `wave` and `hwave`, from
/// `dxil_spv_converter_get_compute_wave_size_range` and `..._heuristic_{min,max}_wave_size`): the
/// `[WaveSize]` range the DXIL declares (victory-shader sets it where the console's lanes matter,
/// lower.rs `s.wave_size`) and dxil-spirv's suggestion (wave32 for groups of up to 32 threads with
/// subgroup operations). vkd3d-proton picks the subgroup size from the same numbers
/// (vkd3d-shader dxil.c:1713-1765, state.c:3195-3283); `pipejob::subgroup_size` mirrors it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Waves {
    pub min: u32,
    pub max: u32,
    pub preferred: u32,
    pub heuristic_min: u32,
    pub heuristic_max: u32,
}

impl Waves {
    /// From dxil-probe's JSON line.
    pub fn from_probe(stdout: &str) -> Option<Waves> {
        let line = stdout.lines().find(|l| l.contains("\"status\""))?;
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        Self::from_meta(&serde_json::json!({ "waves": { "wave": v["wave"], "hwave": v["hwave"] } }))
    }

    /// From a cached meta file's `waves` (written by `keep_in_meta`).
    fn from_meta(meta: &serde_json::Value) -> Option<Waves> {
        let a = |k: &str, i: usize| meta["waves"][k][i].as_u64().map(|x| x as u32);
        Some(Waves { min: a("wave", 0)?, max: a("wave", 1)?, preferred: a("wave", 2)?, heuristic_min: a("hwave", 0)?, heuristic_max: a("hwave", 1)? })
    }

    /// Keeps the numbers in a meta file's JSON (the one place their format is written).
    fn keep_in_meta(self, meta: &mut serde_json::Value) {
        meta["waves"] = serde_json::json!({ "wave": [self.min, self.max, self.preferred], "hwave": [self.heuristic_min, self.heuristic_max] });
    }
}

/// Push block base (words) of a console stage.
pub fn push_base_of(stage: &str) -> u32 {
    if stage == "pixel" || stage == "PS" { 32 } else { 0 }
}

/// A translation's key in `Mem`: the hash, with the push base when it is not 0 (the stem of the
/// SPIR-V file's name while the cache was files).
fn stem(stage: &str, hash: &str) -> String {
    match push_base_of(stage) {
        0 => hash.to_owned(),
        base => format!("{hash}.b{base}"),
    }
}

/// A console stage whose container carries the input signature the pipeline needs.
fn has_inputs(stage: &str) -> bool {
    stage == "vertex"
}

#[derive(Clone, Copy, Debug)]
pub struct SamplerDesc {
    pub filter: u32,
    pub address: [u32; 3],
    pub bias: f32,
    pub aniso: u32,
    pub cmp: u32,
    pub border: u32,
    /// A heap sampler's BorderColor (static samplers have the enum `border` only).
    pub border_rgba: Option<[f32; 4]>,
    pub min_lod: f32,
    pub max_lod: f32,
}

/// Cache entries found unusable (a meta that does not parse or has another shape, SPIR-V that is
/// cut) and made again, since the start; and the first one's shader and reason, for the log. A
/// process killed in mid-write left such entries while the cache was files written in place
/// (audit A25). A database row is written whole or not at all (shaderdb.rs), so this now counts
/// rows of another shape (an older build's) and whatever else should not exist.
pub static CACHE_REMADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FIRST_REMADE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// "N (first: <hash>: <why>)" for the periodic line and `vk-store warm`.
pub fn cache_remade_report() -> String {
    let n = CACHE_REMADE.load(std::sync::atomic::Ordering::Relaxed);
    match FIRST_REMADE.get() {
        Some(first) if n > 0 => format!("{n} (first: {first})"),
        _ => n.to_string(),
    }
}

fn count_remade(hash: &str, why: &str) {
    CACHE_REMADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let _ = FIRST_REMADE.set(format!("{hash}: {why}"));
}

const SPIRV_MAGIC: u32 = 0x0723_0203;

/// A SPIR-V file's words. A file that is not whole words, shorter than a header or without the
/// magic number is an error (it was read with `chunks_exact(4)`: a cut word dropped silently).
pub fn spirv_words(bytes: &[u8]) -> Result<Vec<u32>, String> {
    if bytes.len() < 20 || !bytes.len().is_multiple_of(4) {
        return Err(format!("SPIR-V of {} bytes (cut?)", bytes.len()));
    }
    let words: Vec<u32> = bytes.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect();
    if words[0] != SPIRV_MAGIC {
        return Err(format!("SPIR-V starts with {:#010x}", words[0]));
    }
    Ok(words)
}

/// What the translator is told of the device (victory-shader `set_vkback_host`): its widest subgroup
/// and whether it is AMD hardware. translate-dir's `--host`, so in its fingerprint and the cache's key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Host {
    pub lanes: u32,
    pub rdna: bool,
    /// dxil-probe's `--device` with `lanes`: the smallest subgroup, DenormPreserve for 16- and 64-bit floats.
    pub min_lanes: u32,
    pub denorm: [bool; 2],
}

impl Host {
    pub fn of(instance: &ash::Instance, phys: ash::vk::PhysicalDevice) -> Result<Host, String> {
        let (mut v12, mut v13) = (ash::vk::PhysicalDeviceVulkan12Properties::default(), ash::vk::PhysicalDeviceVulkan13Properties::default());
        let mut p = ash::vk::PhysicalDeviceProperties2::default().push_next(&mut v12).push_next(&mut v13);
        // SAFETY: `phys` is a device of `instance` (the caller's), the chain is three live structs.
        unsafe { instance.get_physical_device_properties2(phys, &mut p) };
        let (rdna, lanes) = (p.properties.vendor_id == 0x1002, v13.max_subgroup_size);
        if lanes != 32 && lanes != 64 {
            return Err(format!("the device's subgroups have up to {lanes} lanes: the translator writes for 32 or 64"));
        }
        Ok(Host { lanes, rdna, min_lanes: v13.min_subgroup_size, denorm: [v12.shader_denorm_preserve_float16, v12.shader_denorm_preserve_float64].map(|b| b == ash::vk::TRUE) })
    }

    /// The first discrete GPU's, the device umem and [`crate::dev::Dev::new`] take: for a tool without one.
    pub fn probe() -> Result<Host, String> {
        let e = |x: ash::vk::Result| format!("vulkan: {x}");
        // SAFETY: an instance of its own, destroyed before the return; nothing else holds its handles.
        unsafe {
            let entry = ash::Entry::load().map_err(|e| e.to_string())?;
            let app = ash::vk::ApplicationInfo::default().api_version(ash::vk::make_api_version(0, 1, 3, 0));
            let instance = entry.create_instance(&ash::vk::InstanceCreateInfo::default().application_info(&app), None).map_err(e)?;
            let host = umem::choose_device(&instance)
                .map_err(|e| e.to_string())
                .and_then(|p| Host::of(&instance, p));
            instance.destroy_instance(None);
            host
        }
    }

    pub(crate) fn args(self) -> [String; 2] {
        ["--host".into(), format!("{},{}", self.lanes, self.rdna as u8)]
    }

    pub fn probe_args(self) -> [String; 2] {
        ["--device".into(), format!("{},{},{},{}", self.min_lanes, self.lanes, self.denorm[0] as u8, self.denorm[1] as u8)]
    }
}

/// The converter's name, as dxil-probe's list of needed libraries and the loader's answer have it.
const CONVERTER: &str = "libdxil-spirv";

/// The bytes that turn DXIL into SPIR-V: dxil-probe itself, then the dxil-spirv library it loads.
/// dxil-probe is a small wrapper, and the library beside it can be built again without a change in
/// the wrapper, so both are in the cache's key.
///
/// Which file is loaded depends on the probe's run path and on `LD_LIBRARY_PATH`, so the system's
/// loader is asked (`LD_TRACE_LOADED_OBJECTS`, what `ldd` does: it lists the libraries and does not
/// start the program). A probe that does not name the library has it linked in, and its own bytes
/// say everything. That is loud: a script that starts another probe looks the same, and a change of
/// that one would go unseen (`VKB_DXIL_PROBE` is the program itself). `Err`: a file cannot be read, or the probe names the library and the loader does
/// not say where it is.
fn converter(probe: &Path) -> Result<Vec<Vec<u8>>, String> {
    let read = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    let mut parts = vec![read(probe)?];
    if !parts[0].windows(CONVERTER.len()).any(|w| w == CONVERTER.as_bytes()) {
        eprintln!("vkback: WARNING {} does not name {CONVERTER}: the shader cache is keyed by the probe file's bytes alone", probe.display());
        return Ok(parts);
    }
    let o = Command::new(probe).env("LD_TRACE_LOADED_OBJECTS", "1").output().map_err(|e| format!("{}: {e}", probe.display()))?;
    // `<tab>libdxil-spirv-c-shared.so.2 => /path/libdxil-spirv-c-shared.so.2 (0x...)`, or `=> not found`.
    for line in String::from_utf8_lossy(&o.stdout).lines() {
        let Some((name, at)) = line.trim().split_once(" => ") else { continue };
        if name.starts_with(CONVERTER) {
            if at == "not found" {
                return Err(format!("{}: the loader does not say where {name} is", probe.display()));
            }
            parts.push(read(Path::new(at.rsplit_once(" (").map_or(at, |(p, _)| p)))?);
        }
    }
    if !o.status.success() || parts.len() == 1 {
        return Err(format!("{}: needs {CONVERTER}, and the loader does not say where it is ({}) {}", probe.display(), o.status, String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(parts)
}

/// BLAKE3 (16 hex digits) of the translate-dir binary and of `converter`'s parts: one build of the
/// tools, for the log (`cache_folder`'s second value).
fn tools_fingerprint(translate_dir: &Path, converter: &[Vec<u8>]) -> Result<String, String> {
    let mut h = blake3::Hasher::new();
    h.update(&std::fs::read(translate_dir).map_err(|e| format!("{}: {e}", translate_dir.display()))?);
    for part in converter {
        h.update(part);
    }
    Ok(h.finalize().to_hex()[..16].to_owned())
}

/// `cache_folder`'s name: BLAKE3 of translate-dir's two words, vkback's own (`VKBACK_STORES_HASH`,
/// build.rs: what it asks of the tools and adds to their answer), `converter`'s parts, what
/// dxil-probe is told of the device, and the value of `DXIL_SPIRV_CONFIG` (`config`), from which the
/// library takes settings that change what it writes.
fn folder_name(said: &str, stores: &str, converter: &[Vec<u8>], host: Host, config: Option<&std::ffi::OsStr>) -> String {
    let mut h = blake3::Hasher::new();
    // Each part by its own hash: no two lists of parts read as one text.
    for part in [said.as_bytes(), stores.as_bytes(), host.probe_args()[1].as_bytes()] {
        h.update(blake3::hash(part).as_bytes());
    }
    // Not set and set to nothing are two settings.
    h.update(blake3::hash(&config.map_or(vec![], |c| [b"=", c.as_encoded_bytes()].concat())).as_bytes());
    for part in converter {
        h.update(blake3::hash(part).as_bytes());
    }
    format!("tr-{}", &h.finalize().to_hex()[..16])
}

/// Check the probe's resource remapper before opening a cache or making a pipeline.
/// The probe reports the set and each binding from the constants its remapper uses.
pub fn check_probe_bindings(probe: &Path) -> Result<(), String> {
    let set = crate::layout::RESOURCE_SET;
    let image = crate::layout::IMAGE_BINDING;
    let buffer = crate::layout::BUFFER_BINDING;
    // Set, sampled image, storage image, uniform and storage texel buffers, read-only
    // and read-write SSBOs, and uniform buffer. Same order as probe.cpp's report.
    let expected = format!("{set} {image} {image} {buffer} {buffer} {buffer} {buffer} {buffer}");
    let fix = "set VKB_DXIL_PROBE to a dxil-probe built from this tree's greenfield/vkback/tools/probe.cpp (docs/tools.md, \"Installed DXIL probe binding check\")";
    let output = Command::new(probe).arg("--resource-bindings").output()
        .map_err(|e| format!("{} --resource-bindings: {e}; {fix}", probe.display()))?;
    let reported = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && reported.trim() == expected {
        return Ok(());
    }
    Err(format!(
        "{}: incompatible dxil-probe resource bindings (--resource-bindings returned {}, {:?}; expected {:?}); {fix}",
        probe.display(), output.status, reported.trim(), expected,
    ))
}

/// The shader cache's name for the tools and switches of this process: `tr-<key>`, the key
/// being BLAKE3 (16 hex digits) of what `translate-dir --fingerprint` prints in this environment,
/// of dxil-probe with the dxil-spirv library it loads (`converter`), of the device's facts
/// dxil-probe is told and of vkback's own part (`folder_name`). Also: the tools' build (`tools_fingerprint`), for the log. It
/// names the translations database (`shaderdb::tr_path`: `<store>/db/tr-<key>.sqlite`); it named
/// a folder of files until 2026-11-28, hence the function's name.
///
/// The one place that names it (rule 3): the live renderer (vkback-unix) and `vk-store
/// warm` both call it, so a warmed cache is the one the run reads. translate-dir is a child that
/// inherits this process's environment, and its `--fingerprint` is victory-shader's
/// `emit::translation_fingerprint()`: the translator's source hash, the value of every `VICTORY_*`
/// switch its source reads (collected by its build.rs), and the host's settings as translate-dir
/// sets them (the early depth test, the wave and heap facts). So a switch added to the
/// translator keys the cache without a change here. Until 2026-11-28 the name listed three
/// switches by hand (`loop-<limit><-memflat0><-early1>-<build>`) while the translator read about
/// twenty: a run with one of the others set filled the shared folder with its shaders and read
/// the default arm's (audit A24; before that prewarm.py put translations under another loop limit
/// than the name said, 435 of 2,589 world shaders differed, 2026-11-27).
///
/// translate-dir's answer is two hex words: victory-shader's fingerprint (its source in token
/// form, so comments and tests do not count, and the switches) and translate-dir's own (its
/// source in token form, Cargo.toml and Cargo.lock: every crate it links, at its locked version).
/// Together they say everything its translations depend on, so its binary's bytes are not in the
/// key and a rebuild that changes no code keeps the cache. dxil-probe and its library (C++ builds,
/// made rarely) are keyed by their bytes; until 2026-12-14 the library was not in the key at all.
///
/// `Err`: the probe's resource bindings are incompatible (`check_probe_bindings`), a tool cannot be
/// read, or translate-dir does not answer `--fingerprint` with two words (a build from before
/// 2026-12-14). There is no key to fall back on that would not share a database between
/// translators, so the callers refuse to start.
pub fn cache_folder(translate_dir: &Path, probe: &Path, host: Host) -> Result<(String, String), String> {
    check_probe_bindings(probe)?;
    let converter = converter(probe)?;
    let build = tools_fingerprint(translate_dir, &converter)?;
    let o = Command::new(translate_dir).arg("--fingerprint").args(host.args()).output().map_err(|e| format!("{} --fingerprint: {e}", translate_dir.display()))?;
    let said = String::from_utf8_lossy(&o.stdout).trim().to_owned();
    let words: Vec<&str> = said.split(' ').collect();
    if !o.status.success() || words.len() != 2 || !words.iter().all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err(format!("{} does not answer --fingerprint with two hex words (built before 2026-12-14? rebuild greenfield/vkback/translate): {}", translate_dir.display(), String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("no output")));
    }
    Ok((folder_name(&said, env!("VKBACK_STORES_HASH"), &converter, host, std::env::var_os("DXIL_SPIRV_CONFIG").as_deref()), build))
}

/// A translation's interface from its meta (`spirv` empty). `Err`: the meta is not JSON of the
/// shape translate-dir writes.
fn parse(stage: &str, meta: &[u8]) -> Result<Translated, String> {
    let meta: serde_json::Value = serde_json::from_slice(meta).map_err(|e| format!("meta: {e}"))?;
    let (user_dwords, roots) = interface(&meta)?;
    let word = |u: &serde_json::Value, i: usize| u[i].as_u64().map(|v| v as u32).ok_or_else(|| format!("meta: user_data entry {u} is not four numbers"));
    let user_words = meta["user_data"]
        .as_array()
        .ok_or("meta: no user_data list")?
        .iter()
        .map(|u| Ok(UserWord { index: word(u, 0)?, slot: word(u, 1)?, root: word(u, 2)?, dword: word(u, 3)? }))
        .collect::<Result<Vec<_>, String>>()?;
    let user_dwords = meta["user_dwords"].as_u64().map_or(user_dwords, |v| v as u32);
    let samplers = samplers(&meta);
    let threads = meta["threads"].as_array().filter(|t| t.len() == 3).map(|t| std::array::from_fn(|i| t[i].as_u64().unwrap_or(1) as u32));
    let row = |r: &serde_json::Value| Some((r[0].as_str()?.to_owned(), r[1].as_u64()? as u32, r[2].as_u64()? as u32, r[3].as_u64()? as u32));
    let inputs = meta["vs_inputs"].as_array().map(|rows| {
        rows.iter()
            .filter_map(|r| {
                let v = row(r);
                if v.is_none() {
                    umem::loud::invariant("translator meta: vs_inputs row malformed (input left out)", || format!("vkback: {stage} row {r}"));
                }
                v
            })
            .collect()
    });
    Ok(Translated { spirv: vec![], stage: stage.to_owned(), user_words, user_dwords, roots, static_samplers: samplers_len(&meta), samplers, push_base: push_base_of(stage), threads, waves: Waves::from_meta(&meta), inputs, kept_per_lane: meta["kept_per_lane"].as_str().map(str::to_owned) })
}

/// The static samplers of a translation's meta (s0, s1, ... as translate-dir lists them).
pub fn samplers(meta: &serde_json::Value) -> Vec<SamplerDesc> {
    // The meta is our translator's output: a missing static-sampler field is our invariant broken
    // (rule 32c; a missing max_lod of 0 would pin sampling to mip 0). 0 as before, loudly.
    let f = |v: &serde_json::Value| {
        v.as_f64().unwrap_or_else(|| {
            umem::loud::invariant("translator meta: static sampler field missing (0 taken)", || format!("vkback: sampler field {v}"));
            0.0
        }) as f32
    };
    let u = |v: &serde_json::Value| {
        v.as_u64().unwrap_or_else(|| {
            umem::loud::invariant("translator meta: static sampler field missing (0 taken)", || format!("vkback: sampler field {v}"));
            0
        }) as u32
    };
    meta["samplers"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|q| SamplerDesc {
                    filter: u(&q["filter"]),
                    address: [u(&q["address"][0]), u(&q["address"][1]), u(&q["address"][2])],
                    bias: f(&q["bias"]),
                    aniso: u(&q["aniso"]),
                    cmp: u(&q["cmp"]),
                    border: u(&q["border"]),
                    border_rgba: None,
                    min_lod: f(&q["min_lod"]),
                    max_lod: f(&q["max_lod"]),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// (user dwords, root descriptors in the order the probe numbers them). `Err`: the meta is not
/// of the shape translate-dir writes (an object with a `user_data` list of number rows and
/// number lists of roots); it was `unwrap`ped, a panic on the translation thread (audit A25).
pub fn interface(meta: &serde_json::Value) -> Result<(u32, Vec<(char, u32)>), String> {
    let rows = meta["user_data"].as_array().ok_or("meta: no user_data list")?;
    let mut max = 0u64;
    for u in rows {
        max = max.max(u[0].as_u64().ok_or_else(|| format!("meta: user_data entry {u} has no index"))? + 1);
    }
    let dwords = (max as u32).div_ceil(4) * 4;
    let mut roots = vec![];
    for (k, c) in [("root_cbvs", 'c'), ("root_srvs", 's'), ("root_uavs", 'u')] {
        for s in meta[k].as_array().into_iter().flatten() {
            roots.push((c, s.as_u64().ok_or_else(|| format!("meta: {k} entry {s} is not a number"))? as u32));
        }
    }
    Ok((dwords, roots))
}

/// An entry of the cache as it was kept in files (before 2026-11-28), checked as a row is checked
/// when it is read, for the import (`vk-store import`): its meta as a row holds it. A vertex
/// shader's (`vertex_container`) gets the container's input signature, which a translation made
/// now has from the start (`Tools::probe_one`).
pub fn checked_meta(meta: &[u8], spirv: &[u8], vertex_container: Option<&[u8]>) -> Result<Vec<u8>, String> {
    spirv_words(spirv)?;
    parse("", meta)?;
    let Some(container) = vertex_container else { return Ok(meta.to_vec()) };
    let mut v: serde_json::Value = serde_json::from_slice(meta).map_err(|e| format!("meta: {e}"))?;
    if v.get("vs_inputs").is_none() {
        v["vs_inputs"] = serde_json::json!(crate::fmt::input_signature(container));
    }
    Ok(serde_json::to_vec(&v).unwrap())
}

fn samplers_len(m: &serde_json::Value) -> u32 {
    m["static_samplers"].as_u64().unwrap_or(0) as u32
}

mod tools;
pub use tools::{Containers, Mem, ToolSet, Tools, DB_ERRORS};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod key_tests;
