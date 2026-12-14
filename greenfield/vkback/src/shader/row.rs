//! What a stored translation holds is decided here and nowhere else: what each tool is told
//! (`Host`, `Programs`), which answer belongs to which shader, what is read from it and added to
//! it, and the row (`Made`).
//!
//! **This whole file is in the translator key** (build.rs, `VKBACK_ROW_HASH`; `cache_folder`), in
//! token form: a comment leaves the key alone, any other change starts a new database. So code that
//! can change a row belongs here, and code that cannot belongs elsewhere (tools.rs: threads,
//! transactions, what is kept in memory). `key_tests.rs` has the three rules that keep it so.
use super::spirv_words;
use crate::shaderdb::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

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
    pub(crate) fn args(self) -> [String; 2] {
        ["--host".into(), format!("{},{}", self.lanes, self.rdna as u8)]
    }

    pub fn probe_args(self) -> [String; 2] {
        ["--device".into(), format!("{},{},{},{}", self.min_lanes, self.lanes, self.denorm[0] as u8, self.denorm[1] as u8)]
    }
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
    pub(super) fn from_meta(meta: &serde_json::Value) -> Option<Waves> {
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

/// A console stage whose container carries the input signature the pipeline needs.
pub(super) fn has_inputs(stage: &str) -> bool {
    stage == "vertex"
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

/// The input signature of a DXBC container (ISG1, or ISGN): (semantic name, index, register,
/// system value).
pub fn input_signature(container: &[u8]) -> Vec<(String, u32, u32, u32)> {
    let u = |o: usize| container.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let mut out = vec![];
    if container.get(..4) != Some(b"DXBC") {
        return out;
    }
    let Some(parts) = u(28) else { return out };
    for i in 0..parts as usize {
        let Some(off) = u(32 + 4 * i) else { break };
        let off = off as usize;
        let four = container.get(off..off + 4);
        let (stride, isg1) = match four {
            Some(b"ISG1") => (32, true),
            Some(b"ISGN") => (24, false),
            _ => continue,
        };
        let data = off + 8;
        let (Some(n), Some(first)) = (u(data), u(data + 4)) else { break };
        for e in 0..n as usize {
            let at = data + first as usize + e * stride;
            let at = if isg1 { at + 4 } else { at };
            let (Some(name_off), Some(index), Some(sysval), Some(reg)) = (u(at), u(at + 4), u(at + 8), u(at + 16)) else { break };
            let name_at = data + name_off as usize;
            let name: String = container.get(name_at..).unwrap_or(&[]).iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
            out.push((name, index, reg, sysval));
        }
        break;
    }
    out
}

/// The pixel shader's part of a rectangle geometry stage's key.
pub(super) fn rect_ps(ps: Option<&str>) -> &str {
    ps.unwrap_or("none")
}

/// One translation as the tools made it. Only this file can make one or change its parts.
pub(super) struct Made {
    hash: String,
    base: u32,
    meta: Vec<u8>,
    spirv: Arc<Vec<u8>>,
    dxil: Option<Vec<u8>>,
}

impl Made {
    pub(super) fn meta(&self) -> &[u8] {
        &self.meta
    }

    pub(super) fn spirv(&self) -> &Arc<Vec<u8>> {
        &self.spirv
    }

    /// Its row in the database.
    pub(super) fn into_row(self) -> Write {
        Write::Shader { hash: self.hash, base: self.base, meta: self.meta, spirv: self.spirv, dxil: self.dxil }
    }
}

/// A shader of a batch that translate-dir has answered for (`Programs::batch`); `Programs::finish`
/// makes it a `Made`.
pub(super) struct Answered {
    stage: String,
    hash: String,
    /// The batch's folder of this stage, and the one in it that has translate-dir's answer.
    dir: PathBuf,
    folder: PathBuf,
}

/// The tools a translation runs, and what they are told of the device.
#[derive(Clone)]
pub(super) struct Programs {
    pub(super) translate_dir: PathBuf,
    pub(super) probe: PathBuf,
    pub(super) host: Host,
}

impl Programs {
    /// One shader from its container: translate-dir, then dxil-probe, in the empty folder `dir`.
    pub(super) fn one(&self, stage: &str, hash: &str, container: &[u8], dir: &Path) -> Result<Made, String> {
        let out = self.translate_one(stage, hash, dir, container)?;
        self.entry_from(stage, hash, &out, container, &dir.join("out.spv"))
    }

    /// translate-dir (parallel) over many shaders (stage, hash) in the empty folder `dir`, each with
    /// the container `read` has of it (none: left out). Its answers do not say which stage was asked
    /// for, and one hash may be asked for under two, so each stage has its own folder and run.
    pub(super) fn batch(&self, shaders: &[&(String, String)], read: impl Fn(&str, &str) -> Option<Arc<Vec<u8>>>, dir: &Path) -> Vec<Answered> {
        let stages: std::collections::BTreeSet<&str> = shaders.iter().map(|(stage, _)| stage.as_str()).collect();
        let mut found = vec![];
        for stage in stages {
            let dir = dir.join(stage);
            let (tin, tout) = (dir.join("in"), dir.join("out"));
            std::fs::create_dir_all(&tin).unwrap();
            for (_, hash) in shaders.iter().filter(|(st, _)| st == stage) {
                if let Some(c) = read(stage, hash) {
                    let _ = std::fs::write(tin.join(format!("{stage}-{hash}.bin")), &*c);
                }
            }
            let _ = self.run_translate_dir(&tin, &tout);
            for d in std::fs::read_dir(&tout).into_iter().flatten().flatten() {
                for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
                    if let Some(h) = f.file_name().to_string_lossy().strip_suffix(".dxil") {
                        found.push(Answered { stage: stage.to_owned(), hash: h.to_owned(), dir: dir.clone(), folder: d.path() });
                    }
                }
            }
        }
        found
    }

    /// dxil-probe over one shader of a batch. Several threads may call it, each with its own.
    pub(super) fn finish(&self, a: &Answered) -> Result<Made, String> {
        let container = std::fs::read(a.dir.join("in").join(format!("{}-{}.bin", a.stage, a.hash))).map_err(|e| e.to_string())?;
        let spv = a.dir.join(format!("{}.spv", a.hash));
        let made = self.entry_from(&a.stage, &a.hash, &a.folder, &container, &spv);
        let _ = std::fs::remove_file(&spv);
        made
    }

    /// The DXIL translate-dir makes of one shader, in the empty folder `dir`, and its row.
    pub(super) fn dxil(&self, stage: &str, hash: &str, container: &[u8], dir: &Path) -> Result<(Vec<u8>, Write), String> {
        let out = self.translate_one(stage, hash, dir, container)?;
        let dxil = std::fs::read(out.join(format!("{hash}.dxil"))).map_err(|e| e.to_string())?;
        Ok((dxil.clone(), Write::Dxil { hash: hash.to_owned(), dxil }))
    }

    /// The rectangle geometry stage of a vertex and a pixel shader (hash, DXIL), made in the empty
    /// folder `dir`, and its row.
    pub(super) fn rect(&self, vs: (&str, &[u8]), ps: Option<(&str, &[u8])>, dir: &Path) -> Result<(Vec<u32>, Write), String> {
        let bytes = self.rect_make(vs.1, ps.map(|p| p.1), dir)?;
        let words = spirv_words(&bytes).map_err(|e| format!("dxil-spirv (rect gs): {e}"))?;
        Ok((words, Write::RectGs { tool: self.rect_tool().to_owned(), vs: vs.0.to_owned(), ps: rect_ps(ps.map(|p| p.0)).to_owned(), spirv: Arc::new(bytes) }))
    }

    /// translate-dir over the containers in `from`, its answers into `to`: what a translation asks
    /// of it, for one shader (`translate_one`) and for many (`batch`).
    fn run_translate_dir(&self, from: &Path, to: &Path) -> std::io::Result<std::process::Output> {
        Command::new(&self.translate_dir).arg(from).arg(to).args(self.host.args()).output()
    }

    /// translate-dir over the one container in `dir`: the folder its output has the shader in.
    fn translate_one(&self, stage: &str, hash: &str, dir: &Path, container: &[u8]) -> Result<PathBuf, String> {
        let (tmp_in, tmp_out) = (dir.join("in"), dir.join("out"));
        std::fs::create_dir_all(&tmp_in).map_err(|e| e.to_string())?;
        let name = format!("{stage}-{hash}.bin");
        std::fs::write(tmp_in.join(&name), container).map_err(|e| format!("{}: {e}", tmp_in.display()))?;
        let o = self.run_translate_dir(&tmp_in, &tmp_out).map_err(|e| e.to_string())?;
        if !o.status.success() {
            return Err(format!("translate-dir: {}", String::from_utf8_lossy(&o.stderr)));
        }
        let mut found = None;
        for d in std::fs::read_dir(&tmp_out).map_err(|e| e.to_string())?.flatten() {
            if d.path().join(format!("{hash}.dxil")).exists() {
                found = Some(d.path());
            }
        }
        found.ok_or_else(|| format!("victory-shader failed on {name}: {}", std::fs::read_to_string(tmp_out.join("failures.tsv")).unwrap_or_default()))
    }

    /// The entry of the shader translate-dir left in `folder`: its meta read, then dxil-probe.
    fn entry_from(&self, stage: &str, hash: &str, folder: &Path, container: &[u8], spv: &Path) -> Result<Made, String> {
        let meta = std::fs::read(folder.join(format!("{hash}.meta.json"))).map_err(|e| e.to_string())?;
        let meta = serde_json::from_slice(&meta).map_err(|e| e.to_string())?;
        self.probe_one((stage, hash, push_base_of(stage)), folder, meta, container, spv)
    }

    /// dxil-probe over the shader translate-dir left in `dir`, writing `spv`: the entry as it is
    /// kept. The meta is translate-dir's with the probe's wave sizes and, for a vertex shader, its
    /// container's input signature.
    fn probe_one(&self, (stage, hash, base): (&str, &str, u32), dir: &Path, mut meta: serde_json::Value, container: &[u8], spv: &Path) -> Result<Made, String> {
        let (dwords, roots) = interface(&meta)?;
        let root_arg = roots.iter().map(|(c, s)| format!("{c}:{s}")).collect::<Vec<_>>().join(",");
        let dxil = dir.join(format!("{hash}.dxil"));
        let mut cmd = Command::new(&self.probe);
        cmd.arg(&dxil).arg(spv).arg("--push-base").arg(base.to_string()).arg("--user-dwords").arg(dwords.to_string()).args(self.host.probe_args());
        if !root_arg.is_empty() {
            cmd.arg("--root").arg(&root_arg);
        }
        let said = cmd.output().map_err(|e| e.to_string()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let out = match said {
            Ok(out) if out.contains("\"status\":\"ok\"") => out,
            other => return Err(format!("dxil-spirv: {}", other.unwrap_or_else(|e| e))),
        };
        if let Some(w) = Waves::from_probe(&out) {
            w.keep_in_meta(&mut meta);
        }
        if has_inputs(stage) {
            meta["vs_inputs"] = serde_json::json!(input_signature(container));
        }
        let spirv = std::fs::read(spv).map_err(|e| format!("dxil-spirv: {}: {e}", spv.display()))?;
        spirv_words(&spirv).map_err(|e| format!("dxil-spirv: {e}"))?;
        // The DXIL too (the rectangle geometry stage reads it, `Tools::dxil`; else a second translate-dir
        // run per shader). Without it the shader still counts: `Tools::dxil` makes it again.
        Ok(Made { hash: hash.to_owned(), base, meta: serde_json::to_vec(&meta).unwrap(), spirv: Arc::new(spirv), dxil: std::fs::read(&dxil).ok() })
    }

    /// The build of the `rect-gs` tool (BLAKE3 of the binary, as `cache_folder` keys dxil-probe in the
    /// shader cache): part of a rectangle geometry stage's key, so a changed `rect_list_gs` is not
    /// hidden by stages an older tool made.
    pub(super) fn rect_tool(&self) -> &'static str {
        static TOOL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        TOOL.get_or_init(|| std::fs::read(self.translate_dir.with_file_name("rect-gs")).map_or_else(|_| "unknown".into(), |b| blake3::hash(&b).to_hex()[..16].to_owned()))
    }

    fn rect_make(&self, vs: &[u8], ps: Option<&[u8]>, dir: &Path) -> Result<Vec<u8>, String> {
        let put = |name: &str, bytes: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, bytes).map(|_| p).map_err(|e| e.to_string())
        };
        let vs_dxil = put("vs.dxil", vs)?;
        let ps_dxil = match ps {
            Some(ps) => put("ps.dxil", ps)?.display().to_string(),
            None => "-".into(),
        };
        let gs_dxil = dir.join("gs.dxil");
        let tool = self.translate_dir.with_file_name("rect-gs");
        let o = Command::new(&tool).arg(&vs_dxil).arg(&ps_dxil).arg(&gs_dxil).output().map_err(|e| format!("{}: {e}", tool.display()))?;
        if !o.status.success() {
            return Err(format!("rect-gs: {}", String::from_utf8_lossy(&o.stderr).trim()));
        }
        let spv = dir.join("gs.spv");
        let o = Command::new(&self.probe).arg(&gs_dxil).arg(&spv).arg("--push-base").arg("0").arg("--user-dwords").arg("0").args(self.host.probe_args()).output().map_err(|e| e.to_string())?;
        let said = String::from_utf8_lossy(&o.stdout);
        if !said.contains("\"status\":\"ok\"") {
            return Err(format!("dxil-spirv (rect gs): {said}"));
        }
        std::fs::read(&spv).map_err(|e| e.to_string())
    }
}
