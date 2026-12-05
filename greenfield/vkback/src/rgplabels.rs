//! `VKB_RGP_LABELS=1` (DIAG): vkback's GPU work as VK_EXT_debug_utils label regions. RADV's RGP layer
//! (`MESA_VK_TRACE=rgp`) writes each one into the trace as a user marker (Mesa
//! `src/amd/vulkan/layers/radv_sqtt_layer.c`, `sqtt_CmdBeginDebugUtilsLabelEXT` / `sqtt_CmdEndDebugUtilsLabelEXT`),
//! so a capture reads in the title's terms, with gpuprof's names (gpuprof.rs). Three levels, each region
//! inside the one above it:
//! 1. per command buffer: `list <n> (<list id>)` for a title list (n counts the frame's lists from 1, as
//!    gpuprof's list numbers; a list split into epochs gets its label again in each command buffer), or
//!    vkback's own: [`EPOCH`], [`CLAMPS`], [`CLAMP_VERIFY`];
//! 2. per pass, as gpuprof's passes: a render pass instance, `render <w>x<h> color [...] depth ...`, or a
//!    run of ops of one kind (`dispatch`, `copy`, `clear`, `indirect (clamp + draw/dispatch)`), or vkback's
//!    own: [`SETUP`], [`FILLS`], [`EXACT`];
//! 3. per run of one title pipeline: `pipeline <id> [<stage> <hash8>+...]` (gpuprof's pipeline ids and
//!    short shader hashes).
//!
//! The present's command buffer (present.rs) carries [`PRESENT`]. Every region opens and closes inside
//! one command buffer, so each buffer is balanced on its own (RGP lists markers per command buffer, and a
//! taped buffer is replayed on another thread).
//!
//! Cost. Off (the default): no extension on the instance, not one Vulkan call, no line; a bool test per
//! gpuprof mark and per hook. On: per hook a look-up in [`Names`] (a name is formatted once, the first time
//! its key comes, and kept for the run: Mesa's common `vkCmdBeginDebugUtilsLabelEXT` keeps the label
//! struct with its pointer, and a taped buffer is replayed later) and one vkCmd*DebugUtilsLabelEXT call or
//! tape op per region edge. Never on in timed runs: RGP's own trace slows the frame far more.
//!
//! Owner: DIAG-0 (Fable ruling forks-deep 2026-12-05, item 2). Reason: RGP showed no title names, so its
//! GPU times could not be tied to title shaders (gpuprof.rs exists for that). Removal: once the DIAG-0
//! captures are read and checked against gpuprof; kept as a debug switch if RGP becomes the GPU profile.
use crate::fx::HashMap;
use crate::{INDIRECT_CLASS, VulkanBackend};
use ash::vk;
use std::ffi::{CStr, CString};

/// vkback's own work: a precise-mode epoch prologue (sync.rs `close_epoch`).
pub(crate) const EPOCH: &CStr = c"vkback: epoch prologue (barriers, descriptor copies, clamps)";
/// The ExecuteIndirect argument clamps of an epoch (sync.rs `clamp_prologue`).
pub(crate) const CLAMPS: &CStr = c"vkback: ExecuteIndirect argument clamps";
/// `VKB_CLAMP_VERIFY`'s checks (sync.rs `verify_clamp`).
pub(crate) const CLAMP_VERIFY: &CStr = c"vkback: clamp verify (VKB_CLAMP_VERIFY)";
/// The setup command buffer's pieces: image init, uploads, clears (`record_setup`).
pub(crate) const SETUP: &CStr = c"vkback: setup (image init, uploads, clears)";
/// Texture fills: detile dispatches, then buffer-to-image copies (fill.rs `record_fill_phases_marked`).
pub(crate) const FILLS: &CStr = c"vkback: texture refresh (detile + copy)";
/// Copies of buffer views not on 4 bytes (exact.rs `exact_copy_due`).
pub(crate) const EXACT: &CStr = c"vkback: copies of views not on 4 bytes";
/// The present: compose into the swapchain image, shots (present.rs).
pub const PRESENT: &CStr = c"vkback: present (compose, shots)";
/// The name every new key gets once the table is full.
const FULL: &CStr = c"vkback: label table full";
/// Names kept at most: far above a run's lists x frame positions, pipelines and target sets.
const CAP: usize = 1 << 16;

/// `VKB_RGP_LABELS`: unset or 0 = off, 1 = on; any other value stops the start (rule 2). Read once.
pub fn switch() -> Result<bool, String> {
    static S: std::sync::OnceLock<Result<bool, String>> = std::sync::OnceLock::new();
    S.get_or_init(|| parse(std::env::var("VKB_RGP_LABELS"))).clone()
}

fn parse(v: Result<String, std::env::VarError>) -> Result<bool, String> {
    match v.as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("0") => Ok(false),
        Ok("1") => Ok(true),
        v => Err(format!("VKB_RGP_LABELS is 0 or 1, not {v:?}")),
    }
}

/// The device's label functions when the switch is on (`Dev::from_umem`), with the start line; a loud
/// error and no labels when the instance lacks VK_EXT_debug_utils (umem enables it where the loader
/// offers it, `Config::debug_labels`).
pub(crate) fn device(m: &umem::Memory, instance: &ash::Instance, dev: &ash::Device) -> Result<Option<ash::ext::debug_utils::Device>, String> {
    if !switch()? {
        return Ok(None);
    }
    if !m.has_debug_utils() {
        eprintln!("vkback rgp-labels: ERROR VKB_RGP_LABELS=1 but VK_EXT_debug_utils is not enabled on the instance: this run records NO labels");
        umem::loud::fail("VKB_RGP_LABELS=1 without VK_EXT_debug_utils on the instance (no labels)", || "the Vulkan loader does not offer the extension".into());
        return Ok(None);
    }
    eprintln!(
        "vkback rgp-labels: on (DIAG): VK_EXT_debug_utils label regions per list, pass and title pipeline, and vkback's own work; \
         RGP shows them with MESA_VK_TRACE=rgp. Never in timed runs."
    );
    Ok(Some(ash::ext::debug_utils::Device::new(instance, dev)))
}

/// What a name is made from. Pipelines count their shader indices in (a title id may be reused for
/// another pipeline after its destruction).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    List(u32, u64),
    Pipe(u64, u64),
    /// Width, height, number of colour targets, their formats then the depth format (`NONE_FMT`: none,
    /// `UNKNOWN_FMT`: not a known image).
    Render(u32, u32, u8, [i32; 9]),
    Kind(&'static str),
}

const NONE_FMT: i32 = i32::MIN;
const UNKNOWN_FMT: i32 = i32::MIN + 1;

/// The names made so far, by key: each is leaked once and lives for the run.
#[derive(Default)]
pub(crate) struct Names {
    map: HashMap<Key, &'static CStr>,
    full: bool,
}

impl Names {
    pub(crate) fn get(&self, key: &Key) -> Option<&'static CStr> {
        self.map.get(key).copied()
    }

    /// Keeps `name` for `key` (a NUL inside is cut there); past [`CAP`] names, [`FULL`] (logged once).
    pub(crate) fn insert(&mut self, key: Key, name: String) -> &'static CStr {
        if self.map.len() >= CAP {
            if !self.full {
                self.full = true;
                umem::loud::invariant("rgp-labels: the label name table is full; new names show as one label", || format!("{CAP} names"));
            }
            return FULL;
        }
        let mut bytes = name.into_bytes();
        bytes.truncate(bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()));
        let c: &'static CStr = Box::leak(CString::new(bytes).unwrap_or_default().into_boxed_c_str());
        self.map.insert(key, c);
        c
    }
}

/// A level-2 region: a render pass instance (never continued by another), or a run of one kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Pass {
    Render,
    Run(&'static CStr),
}

/// One label call.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cmd {
    Begin(&'static CStr),
    End,
}

/// The open regions of one command buffer.
struct Open {
    cb: vk::CommandBuffer,
    top: bool,
    pass: Option<Pass>,
    pipe: Option<u64>,
}

/// Command buffers recording with open regions at once beyond which the oldest are taken as lost
/// (a buffer dropped without its end mark, e.g. after a device loss): far above the 2-3 a list uses.
const OPEN_MAX: usize = 32;

/// The region nesting per command buffer: decides the label calls, records none (unit-testable).
#[derive(Default)]
pub(crate) struct Stack {
    open: Vec<Open>,
}

impl Stack {
    fn at(&mut self, cb: vk::CommandBuffer) -> &mut Open {
        if let Some(i) = self.open.iter().position(|o| o.cb == cb) {
            return &mut self.open[i];
        }
        if self.open.len() >= OPEN_MAX {
            umem::loud::invariant("rgp-labels: command buffers with open label regions pile up (a buffer ended without its end mark)", || format!("{} open", self.open.len()));
            self.open.remove(0);
        }
        self.open.push(Open { cb, top: false, pass: None, pipe: None });
        self.open.last_mut().unwrap()
    }

    fn close_pipe(o: &mut Open, out: &mut dyn FnMut(Cmd)) {
        if o.pipe.take().is_some() {
            out(Cmd::End);
        }
    }

    fn close_pass(o: &mut Open, out: &mut dyn FnMut(Cmd)) {
        Self::close_pipe(o, out);
        if o.pass.take().is_some() {
            out(Cmd::End);
        }
    }

    /// The command buffer's own region (level 1), first in it.
    pub(crate) fn start(&mut self, cb: vk::CommandBuffer, name: &'static CStr, out: &mut dyn FnMut(Cmd)) {
        let o = self.at(cb);
        Self::close_pass(o, out);
        if o.top {
            out(Cmd::End);
        }
        out(Cmd::Begin(name));
        o.top = true;
    }

    /// A pass (level 2): continues an open run of the same kind, else closes what is open below level 1.
    pub(crate) fn pass(&mut self, cb: vk::CommandBuffer, pass: Pass, name: &'static CStr, out: &mut dyn FnMut(Cmd)) {
        let o = self.at(cb);
        if pass != Pass::Render && o.pass == Some(pass) {
            return;
        }
        Self::close_pass(o, out);
        out(Cmd::Begin(name));
        o.pass = Some(pass);
    }

    /// The title pipeline `id` runs from here (level 3).
    pub(crate) fn pipe(&mut self, cb: vk::CommandBuffer, id: u64, name: &'static CStr, out: &mut dyn FnMut(Cmd)) {
        let o = self.at(cb);
        if o.pipe == Some(id) {
            return;
        }
        Self::close_pipe(o, out);
        out(Cmd::Begin(name));
        o.pipe = Some(id);
    }

    /// A render pass instance ended: its region closes (a run stays open).
    pub(crate) fn render_end(&mut self, cb: vk::CommandBuffer, out: &mut dyn FnMut(Cmd)) {
        if let Some(o) = self.open.iter_mut().find(|o| o.cb == cb)
            && o.pass == Some(Pass::Render)
        {
            Self::close_pass(o, out);
        }
    }

    /// The command buffer ends: every region still open in it closes.
    pub(crate) fn end(&mut self, cb: vk::CommandBuffer, out: &mut dyn FnMut(Cmd)) {
        if let Some(i) = self.open.iter().position(|o| o.cb == cb) {
            let mut o = self.open.swap_remove(i);
            Self::close_pass(&mut o, out);
            if o.top {
                out(Cmd::End);
            }
        }
    }
}

/// The backend's label state.
pub(crate) struct Labels {
    /// The switch is on and the device has the label functions (`Dev::labels`).
    pub(crate) on: bool,
    names: Names,
    stack: Stack,
    /// The current list's level-1 name, and lists begun since the last present.
    list: &'static CStr,
    lists: u32,
}

impl Labels {
    pub(crate) fn new(on: bool) -> Labels {
        Labels { on, names: Names::default(), stack: Stack::default(), list: c"list", lists: 0 }
    }
}

/// A list's level-1 name (gpuprof's list line: `list <n> (<title id>)`).
pub(crate) fn list_name(n: u32, id: u64) -> String {
    format!("list {n} ({id:#x})")
}

/// A run's level-2 name: gpuprof's op kind (`op: ` cut), vkback's texture refresh as its own.
pub(crate) fn kind_name(kind: &str) -> String {
    match kind {
        "texture refresh" => FILLS.to_string_lossy().into_owned(),
        k => k.to_owned(),
    }
}

/// A pipeline's level-3 name (gpuprof's ids and short shader hashes).
pub(crate) fn pipe_name(id: u64, short: &str) -> String {
    format!("pipeline {id:#x} [{short}]")
}

/// Records the label calls `Stack` decided, through the tape (rule 10).
fn emit(vk: &crate::tape::Tape, cb: vk::CommandBuffer) -> impl FnMut(Cmd) + '_ {
    move |c| unsafe {
        match c {
            Cmd::Begin(n) => vk.cmd_begin_label(cb, n),
            Cmd::End => vk.cmd_end_label(cb),
        }
    }
}

impl VulkanBackend {
    /// A gpuprof mark (gpuprof.rs `mark`): a command buffer's start and end, an op's kind and pipeline.
    #[inline]
    pub(crate) fn rgp_mark(&mut self, cb: vk::CommandBuffer, label: &'static str) {
        if self.rgp.on {
            self.rgp_mark_on(cb, label);
        }
    }

    fn rgp_mark_on(&mut self, cb: vk::CommandBuffer, label: &'static str) {
        match label {
            crate::gpuprof::END => self.rgp.stack.end(cb, &mut emit(&self.vk, cb)),
            crate::gpuprof::LIST_START => self.rgp.stack.start(cb, self.rgp.list, &mut emit(&self.vk, cb)),
            crate::gpuprof::EPOCH_PROLOGUE => self.rgp.stack.start(cb, EPOCH, &mut emit(&self.vk, cb)),
            _ => {
                let Some(kind) = label.strip_prefix("op: ") else { return };
                // A draw (or an indirect one) in the open render pass: only its pipeline. A draw that
                // begins a render pass gets both at `rgp_render`.
                let continues = self.pass_open.is_some() && (label == "op: draw" || label == INDIRECT_CLASS);
                if !continues {
                    if label == "op: draw" {
                        return;
                    }
                    let key = Key::Kind(kind);
                    let name = match self.rgp.names.get(&key) {
                        Some(n) => n,
                        None => self.rgp.names.insert(key, kind_name(kind)),
                    };
                    self.rgp.stack.pass(cb, Pass::Run(name), name, &mut emit(&self.vk, cb));
                }
                if label == "op: draw" || label == "op: dispatch" || label == INDIRECT_CLASS {
                    self.rgp_pipe(cb);
                }
            }
        }
    }

    /// The current title pipeline's region (level 3).
    fn rgp_pipe(&mut self, cb: vk::CommandBuffer) {
        let p = self.rec.cur_pipeline;
        let shaders = self.pipelines.get(&p).map_or(0, |i| i.shaders.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, (_, x)| (h ^ u64::from(*x)).wrapping_mul(0x100_0000_01b3)));
        let key = Key::Pipe(p, shaders);
        let name = match self.rgp.names.get(&key) {
            Some(n) => n,
            None => {
                let s = pipe_name(p, &self.pipe_short(p));
                self.rgp.names.insert(key, s)
            }
        };
        self.rgp.stack.pipe(cb, p, name, &mut emit(&self.vk, cb));
    }

    /// A title list begins (gpuprof.rs `list_marks`, before its first mark).
    #[inline]
    pub(crate) fn rgp_list(&mut self, list: u64) {
        if self.rgp.on {
            self.rgp.lists += 1;
            let key = Key::List(self.rgp.lists, list);
            self.rgp.list = match self.rgp.names.get(&key) {
                Some(n) => n,
                None => self.rgp.names.insert(key, list_name(self.rgp.lists, list)),
            };
        }
    }

    /// A render pass instance begins in `cb` (gpuprof.rs `prof_render_pass`): its region and the
    /// pipeline's.
    #[inline]
    pub(crate) fn rgp_render(&mut self, cb: vk::CommandBuffer, ext: vk::Extent2D) {
        if self.rgp.on {
            self.rgp_render_on(cb, ext);
        }
    }

    fn rgp_render_on(&mut self, cb: vk::CommandBuffer, ext: vk::Extent2D) {
        let fmt = |t: &frame::backend::TargetRef| self.images.get(&t.resource).map_or(UNKNOWN_FMT, |i| i.fmt.as_raw());
        let mut f = [NONE_FMT; 9];
        for (i, t) in self.rec.targets.iter().take(8).enumerate() {
            f[i] = fmt(t);
        }
        f[8] = self.rec.depth_target.as_ref().map_or(NONE_FMT, fmt);
        let key = Key::Render(ext.width, ext.height, self.rec.targets.len().min(255) as u8, f);
        let name = match self.rgp.names.get(&key) {
            Some(n) => n,
            None => {
                let s = self.render_desc(ext);
                self.rgp.names.insert(key, s)
            }
        };
        self.rgp.stack.pass(cb, Pass::Render, name, &mut emit(&self.vk, cb));
        self.rgp_pipe(cb);
    }

    /// The open render pass ended (`end_pass`).
    #[inline]
    pub(crate) fn rgp_pass_end(&mut self, cb: vk::CommandBuffer) {
        if self.rgp.on {
            self.rgp.stack.render_end(cb, &mut emit(&self.vk, cb));
        }
    }

    /// vkback's own command buffer `cb` begins: its level-1 region.
    #[inline]
    pub(crate) fn rgp_start(&mut self, cb: vk::CommandBuffer, name: &'static CStr) {
        if self.rgp.on {
            self.rgp.stack.start(cb, name, &mut emit(&self.vk, cb));
        }
    }

    /// vkback's own work in `cb` from here (level 2, continued by the next piece of the same kind).
    #[inline]
    pub(crate) fn rgp_run(&mut self, cb: vk::CommandBuffer, name: &'static CStr) {
        if self.rgp.on {
            self.rgp.stack.pass(cb, Pass::Run(name), name, &mut emit(&self.vk, cb));
        }
    }

    /// `cb` ends (outside the marks): every region open in it closes.
    #[inline]
    pub(crate) fn rgp_end(&mut self, cb: vk::CommandBuffer) {
        if self.rgp.on {
            self.rgp.stack.end(cb, &mut emit(&self.vk, cb));
        }
    }

    /// A present: list numbers start again at 1, as gpuprof's for its frame.
    #[inline]
    pub fn rgp_present(&mut self) {
        self.rgp.lists = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash::vk::Handle;

    fn cb(n: u64) -> vk::CommandBuffer {
        vk::CommandBuffer::from_raw(n)
    }

    /// Runs `f` on a stack and returns the label calls it decided.
    fn calls(st: &mut Stack, f: impl FnOnce(&mut Stack, &mut dyn FnMut(Cmd))) -> Vec<Cmd> {
        let mut v = vec![];
        f(st, &mut |c| v.push(c));
        v
    }

    #[test]
    fn the_switch_is_strict() {
        assert_eq!(parse(Err(std::env::VarError::NotPresent)), Ok(false));
        assert_eq!(parse(Ok("0".into())), Ok(false));
        assert_eq!(parse(Ok("1".into())), Ok(true));
        for bad in ["", "2", "on", "1 ", "true"] {
            assert!(parse(Ok(bad.into())).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_are_made_once_and_kept() {
        let mut n = Names::default();
        let key = Key::List(3, 0xabc);
        assert!(n.get(&key).is_none());
        let a = n.insert(key, list_name(3, 0xabc));
        assert_eq!(a, c"list 3 (0xabc)");
        let b = n.get(&key).unwrap();
        // The same pointer: the driver and the tape may keep it.
        assert!(std::ptr::eq(a, b));
        assert_eq!(n.insert(Key::Kind("x"), "a\0b".into()), c"a");
    }

    #[test]
    fn a_full_table_gives_one_name() {
        let mut n = Names::default();
        for i in 0..CAP as u64 {
            n.insert(Key::Pipe(i, 0), String::new());
        }
        assert_eq!(n.insert(Key::Pipe(u64::MAX, 0), "late".into()), FULL);
        assert!(n.get(&Key::Pipe(u64::MAX, 0)).is_none());
    }

    #[test]
    fn names_match_gpuprof() {
        assert_eq!(pipe_name(0x1f, "vs 0123abcd+ps 89abcdef"), "pipeline 0x1f [vs 0123abcd+ps 89abcdef]");
        assert_eq!(kind_name("dispatch"), "dispatch");
        assert_eq!(kind_name("indirect (clamp + draw/dispatch)"), "indirect (clamp + draw/dispatch)");
        assert_eq!(kind_name("texture refresh"), FILLS.to_str().unwrap());
        // The kinds come from gpuprof's op marks.
        assert!(INDIRECT_CLASS.starts_with("op: "));
    }

    #[test]
    fn regions_nest_and_balance_per_command_buffer() {
        let (a, b) = (cb(1), cb(2));
        let (l, r, d, p1, p2) = (c"list 1 (0x10)", c"render", c"dispatch", c"pipeline 0x1", c"pipeline 0x2");
        let mut st = Stack::default();
        let v = calls(&mut st, |s, o| {
            s.start(a, l, o);
            s.pass(a, Pass::Render, r, o);
            s.pipe(a, 1, p1, o);
            s.pipe(a, 1, p1, o);
            s.pipe(a, 2, p2, o);
            // A clamp prologue between: its own buffer.
            s.start(b, CLAMPS, o);
            s.render_end(a, o);
            s.pass(a, Pass::Run(d), d, o);
            s.pipe(a, 1, p1, o);
            s.pass(a, Pass::Run(d), d, o);
            s.end(b, o);
            s.end(a, o);
        });
        use Cmd::*;
        assert_eq!(v, vec![Begin(l), Begin(r), Begin(p1), End, Begin(p2), Begin(CLAMPS), End, End, Begin(d), Begin(p1), End, End, End, End]);
        assert!(st.open.is_empty());
    }

    #[test]
    fn a_new_render_pass_is_a_new_region() {
        let a = cb(1);
        let mut st = Stack::default();
        let v = calls(&mut st, |s, o| {
            s.pass(a, Pass::Render, c"r", o);
            s.pass(a, Pass::Render, c"r", o);
            s.render_end(a, o);
            s.render_end(a, o);
            s.end(a, o);
        });
        assert_eq!(v, vec![Cmd::Begin(c"r"), Cmd::End, Cmd::Begin(c"r"), Cmd::End]);
    }

    #[test]
    fn a_restart_closes_what_was_open() {
        let a = cb(1);
        let mut st = Stack::default();
        let v = calls(&mut st, |s, o| {
            s.start(a, c"l", o);
            s.pass(a, Pass::Run(c"copy"), c"copy", o);
            s.start(a, c"l", o);
            s.end(a, o);
            s.end(a, o);
        });
        assert_eq!(v, vec![Cmd::Begin(c"l"), Cmd::Begin(c"copy"), Cmd::End, Cmd::End, Cmd::Begin(c"l"), Cmd::End]);
    }

    #[test]
    fn lost_buffers_do_not_pile_up() {
        let mut st = Stack::default();
        let v = calls(&mut st, |s, o| {
            for i in 0..(OPEN_MAX as u64 + 5) {
                s.start(cb(i + 1), c"l", o);
            }
        });
        assert_eq!(v.len(), OPEN_MAX + 5);
        assert_eq!(st.open.len(), OPEN_MAX);
    }
}
