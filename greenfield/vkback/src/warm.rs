//! Pipeline warm-up (live): the pipelines draws asked for in earlier runs are made again while the
//! title boots and loads, as soon as it creates them, before a draw asks.
//!
//! Mirrors the D3D12 path's early list (victory-gpu `pipeline::library`, `wanted_early` /
//! `note_used`, decision 0007): the title creates some 84,000 pipelines while it loads and draws
//! with a few thousand; the ones a draw used before are known by key, and when the title creates
//! one of them its pipeline is started on the workers at once. A pipeline met for the first time
//! is still made when a draw wants it (within the frame's wait budget).
//!
//! The list is the shader store's own list of recorded pipelines (shaderstore.rs, `pipelines` in
//! `source.sqlite`): every pipeline a draw or dispatch used is recorded there with its shaders
//! and state, and a pipeline's key here (`key_of`: the BLAKE3 of the shader hashes, stage and
//! container, and the graphics state) follows from exactly those. So the run's start read
//! (`shaderstore::read_start`, on a translation thread) computes the keys of the store's pipelines
//! and the renderer takes them at a present (`VulkanBackend::warm_loaded`); pipelines the title
//! creates before that are judged when the list comes (`Warm::loaded`). Keys of this run's draws
//! are known at once in memory and reach the next run through the store's record of the pipeline
//! (`store_used`).
//!
//! Until 2026-11-28 the list was a file of its own per translator build and device
//! (`warm-<fingerprint>.txt` beside the Vulkan pipeline cache), read by the renderer at its start
//! and appended to at presents: file IO on the renderer (rule 31), a second copy of what the store
//! records (rule 3), and empty after every translator change although the keys depend on neither
//! the translator nor the driver: the first run of each new translator build made every pipeline
//! at its first draw. A run without a store (`VKB_SHADER_STORE=0`) knows only its own draws.

use crate::fx::FxSet;
use frame::objects::PipelineInfo;

#[derive(Default)]
pub struct Warm {
    known: FxSet<[u8; 16]>,
    /// Whether the list of earlier runs is in, and pipelines the title created before that.
    loaded: bool,
    unjudged: Vec<(u64, [u8; 16], PipelineInfo)>,
    /// Pipeline objects created by the title whose key is known: to start.
    pub pending: Vec<u64>,
    /// Started early, found built or being made at their first draw (counts for the profile).
    pub started: u64,
}

impl Warm {
    pub fn known_len(&self) -> usize {
        self.known.len()
    }

    /// The title created pipeline `id` (key `key`): `Some(true)` known, `Some(false)` not, `None`
    /// when the list is not in yet (kept, and returned by `loaded` if it is known then).
    pub fn created(&mut self, id: u64, key: [u8; 16], info: &PipelineInfo) -> Option<bool> {
        if !self.loaded && !self.known.contains(&key) {
            self.unjudged.push((id, key, info.clone()));
            return None;
        }
        Some(self.known.contains(&key))
    }

    /// The title released object `id` (`listed`: a pipeline waiting to be started).
    pub fn gone(&mut self, id: u64, listed: bool) {
        if listed {
            self.pending.retain(|&p| p != id);
        }
        if !self.unjudged.is_empty() {
            self.unjudged.retain(|(p, ..)| *p != id);
        }
    }

    /// The list of earlier runs is read: the pipelines created meanwhile whose key it has.
    pub fn loaded(&mut self, keys: Vec<[u8; 16]>) -> Vec<(u64, [u8; 16], PipelineInfo)> {
        self.known.extend(keys);
        self.loaded = true;
        let known = &self.known;
        std::mem::take(&mut self.unjudged).into_iter().filter(|(_, k, _)| known.contains(k)).collect()
    }

    /// A draw or dispatch wanted the pipeline with `key`: whether it is new on the list.
    pub fn used(&mut self, key: [u8; 16]) -> bool {
        self.known.insert(key)
    }
}

impl crate::VulkanBackend {
    /// Live: the warm-up list (`warm`), empty until the start read brings the store's pipelines
    /// (`warm_loaded`). Independent of the Vulkan pipeline cache file (`pcache_path`, off under
    /// `VKB_NO_PIPELINE_CACHE`): the list is the shader store's record (warm.rs), so a run without
    /// the file still starts the pipelines earlier runs drew with.
    pub fn warm_init(&mut self) {
        self.warm = Some(Warm::default());
        let driver = crate::pipejob::driver_id(&unsafe { self.d.instance.get_physical_device_properties(self.d.phys) });
        self.ahead = crate::premake::init(crate::premake::mark_scope(&driver, std::env::var_os("MESA_SHADER_CACHE_DISABLE").as_deref(), std::env::var_os("MESA_SHADER_CACHE_DIR").as_deref()));
        let radv = crate::dev::is_radv(&self.d.instance, self.d.phys);
        if let Some(a) = self.ahead.as_mut() {
            a.radv = radv;
        }
    }

    /// Live: the title created pipeline `id` (at the event, before its first use): started early
    /// if a draw used it in an earlier run; else built ahead when that is on (premake.rs).
    pub fn warm_title_created(&mut self, id: u64, info: &PipelineInfo) {
        if self.warm.is_none() && self.ahead.is_none() {
            return;
        }
        let Some(k) = key(info, &self.cfg.shaders) else { return };
        let known = self.warm.as_mut().and_then(|w| w.created(id, k, info));
        if known == Some(true) {
            self.warm_infos.insert(id, (k, info.clone()));
            self.warm.as_mut().unwrap().pending.push(id);
        } else if let Some(a) = self.ahead.as_mut() {
            a.title_created(id, k, info, &self.cfg.shaders);
        }
    }

    /// Live: the title released object `id`: a pipeline the warm-up started for it is let go.
    pub fn warm_gone(&mut self, id: u64) {
        if let Some(a) = self.ahead.as_mut() {
            a.gone(id);
        }
        let listed = self.warm_infos.remove(&id).is_some();
        if let Some(w) = self.warm.as_mut() {
            w.gone(id, listed);
        }
        if self.warm_inserted.remove(&id) {
            self.pipelines.remove(&id);
            self.making.remove(&id);
            self.warm_started.remove(&id);
            // (As create_object does with a replaced pipeline: the entry goes, the Vulkan pipeline
            // is not destroyed, recorded work may still use it.)
            self.built.remove(&id);
        }
    }

    /// A draw wanted the pipeline with `key`: known for the rest of this run (the next run has
    /// it from the store's record of the pipeline, `store_used`). Whether it was new: neither on
    /// the list of earlier runs nor drawn before in this one.
    pub(crate) fn warm_used(&mut self, key: [u8; 16]) -> bool {
        self.warm.as_mut().is_some_and(|w| w.used(key))
    }

    /// The start read brought the keys of the store's pipelines: pipelines the title created
    /// meanwhile that are among them are started like the others. How many keys are known now.
    pub fn warm_loaded(&mut self, keys: Vec<[u8; 16]>) -> usize {
        let Some(w) = self.warm.as_mut() else { return 0 };
        let late = w.loaded(keys);
        // These were given to build ahead too (not judged yet): the warm-up's now.
        if let Some(a) = self.ahead.as_mut() {
            a.claim(&late.iter().map(|(id, ..)| *id).collect::<Vec<_>>());
        }
        for (id, k, info) in late {
            w.pending.push(id);
            self.warm_infos.insert(id, (k, info));
        }
        self.warm.as_ref().map_or(0, |w| w.known_len())
    }
}

/// The key of a pipeline: its shaders (stage and container hash) and graphics state.
pub fn key(info: &PipelineInfo, shaders: &[(String, String)]) -> Option<[u8; 16]> {
    if info.graphics_bad {
        return None;
    }
    let mut stages = Vec::with_capacity(info.shaders.len());
    for (stage, idx) in &info.shaders {
        stages.push((stage.as_str(), shaders.get(*idx as usize)?.1.as_str()));
    }
    Some(key_of(stages.into_iter(), info.graphics.as_deref()))
}

/// `key` from the stages' (stage, container hash in hex) and the state: the one place the key is
/// made, for a pipeline of this run and for one the store recorded.
pub fn key_of<'a>(stages: impl Iterator<Item = (&'a str, &'a str)>, graphics: Option<&frame::gfx::GraphicsState>) -> [u8; 16] {
    let mut h = blake3::Hasher::new();
    for (stage, hash) in stages {
        h.update(stage.as_bytes());
        h.update(b":");
        h.update(hash.as_bytes());
        h.update(b";");
    }
    // The state's Debug form: every field, in a fixed order, the same in every run of a build.
    if let Some(g) = graphics {
        h.update(format!("{g:?}").as_bytes());
    }
    h.finalize().as_bytes()[..16].try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pipelines the title creates before the list is read are judged when it comes.
    #[test]
    fn a_pipeline_created_before_the_list_is_in_is_judged_later() {
        let info = PipelineInfo { shaders: vec![], graphics: None, graphics_bad: false };
        let mut w = Warm::default();
        assert_eq!(w.created(1, [1; 16], &info), None);
        assert_eq!(w.created(2, [2; 16], &info), None);
        assert_eq!(w.created(3, [3; 16], &info), None);
        w.gone(3, false);
        // A key used in this run is known at once.
        assert!(w.used([9; 16]) && !w.used([9; 16]));
        assert_eq!(w.created(4, [9; 16], &info), Some(true));
        let late: Vec<u64> = w.loaded(vec![[1; 16], [3; 16]]).into_iter().map(|(id, ..)| id).collect();
        assert_eq!(late, [1], "2 is not on the list, 3 was released");
        assert_eq!((w.created(5, [1; 16], &info), w.created(6, [7; 16], &info), w.known_len()), (Some(true), Some(false), 3));
    }

    /// The key of a pipeline of this run is the key the start read makes of the store's record of
    /// it (stage and hash of each shader, the state): else nothing would be started early.
    #[test]
    fn a_recorded_pipeline_has_the_key_of_the_titles() {
        let shaders = vec![("pixel".to_string(), "bb".repeat(16)), ("vertex".to_string(), "aa".repeat(16))];
        let info = PipelineInfo { shaders: vec![("vertex".into(), 1), ("pixel".into(), 0)], graphics: None, graphics_bad: false };
        let recorded = [("vertex", "aa".repeat(16)), ("pixel", "bb".repeat(16))];
        assert_eq!(key(&info, &shaders), Some(key_of(recorded.iter().map(|(st, h)| (*st, h.as_str())), None)));
        assert_ne!(key(&info, &shaders), Some(key_of(recorded.iter().rev().map(|(st, h)| (*st, h.as_str())), None)));
        assert_eq!(key(&PipelineInfo { shaders: vec![("vertex".into(), 7)], graphics: None, graphics_bad: false }, &shaders), None);
        assert_eq!(key(&PipelineInfo { graphics_bad: true, ..info }, &shaders), None);
    }
}
