//! The draw state of a title list, for vkback: what the title set that decides which descriptor
//! slots a draw, dispatch or indirect execution reads (pipeline, descriptor heaps, root
//! arguments, topology). At each such call the slots its shaders read through their tables go to
//! vkback with the call (`record::slot`), as the title's words at that point; vkback runs the
//! work itself. (The D3D12 path that bound all of this on a host list went on 2026-11-29.)

use victory_shader::emit::{HostShader, USER_VIEW_ADDRESS};
use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

use crate::object::This;
use crate::pipeline::host::HostPipeline;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// A root argument as the title set it.
#[derive(Debug, Clone, Default)]
enum Root {
    #[default]
    None,
    /// A descriptor table's first descriptor (an address in a heap).
    Table(u64),
    Constants(Vec<u32>),
    /// A root view (its address goes to vkback with the call; no slot read follows from it).
    View,
}

fn set(roots: &mut Vec<Root>, slot: u32, root: Root) {
    let slot = slot as usize;
    if roots.len() <= slot {
        roots.resize(slot + 1, Root::None);
    }
    roots[slot] = root;
}

/// The console's own topology for rectangle lists.
const RECTANGLES: u32 = 17;

/// A table of more slots than this is not read: a sanity bound on the slot count a shader's
/// constant offset or root-indexed views make (2^18, the dynamic slots the D3D12 path had for
/// such tables; no table of the title comes near it).
const TABLE_MOST: u32 = 1 << 18;

/// Which descriptor slots a program reads through the title's tables, worked out once from its resources.
#[derive(Debug, Default)]
pub(crate) struct TableReads {
    /// Single entries: the table's root parameter and the bytes from its start.
    entries: Vec<(u8, u32)>,
    /// Tables with constant buffers among them, read from their start: the root parameter, the last entry the code names, and
    /// what picks others by root constants.
    whole: Vec<(u8, u32, Vec<RootIndexedView>)>,
    /// Entries host words take the address of (`USER_VIEW_ADDRESS`), as `entries`.
    addressed: Vec<(u8, u32)>,
}

impl TableReads {
    pub(crate) fn of(used: &[UsedResource], host: &HostShader) -> TableReads {
        let tables = || used.iter().filter(|u| u.root == RootType::Table);
        let mut reads = TableReads::default();
        for slot in tables().filter(|u| u.kind == ResourceType::Cbv).map(|u| u.slot) {
            if reads.whole.iter().all(|w| w.0 != slot) {
                let last = tables().filter(|u| u.slot == slot).map(|u| u.table_offset_dwords / 8).max().unwrap_or(0);
                reads.whole.push((slot, last, host.root_indexed_views.iter().filter(|v| v.table_slot == slot).copied().collect()));
            }
        }
        reads.entries.extend(tables().filter(|u| reads.whole.iter().all(|w| w.0 != u.slot)).map(|u| (u.slot, u.table_offset_dwords * 4)));
        let addressed = |u: &RootType| matches!(u, RootType::Other(kind) if (USER_VIEW_ADDRESS..USER_VIEW_ADDRESS + 2).contains(kind));
        reads.addressed.extend(host.user_data.iter().filter(|u| addressed(&u.root)).map(|u| (u.slot, u.dword * 4)));
        reads
    }
}

/// A table a list read, for the dedupe of repeated table reads ([`State::bind`]).
struct FreshTable {
    /// No entry acts on a depth twin: a repeat may be left out.
    twin_free: bool,
    /// The list's epoch ([`State::changed`]) when it was read.
    epoch: u64,
}

/// What one title list has set.
#[derive(Default)]
pub(crate) struct State {
    pipeline: usize,
    /// Where the view heap and the sampler heap bound are (start and end).
    heaps: [(u64, u64); 2],
    graphics: Vec<Root>,
    compute: Vec<Root>,
    /// The title's primitive topology.
    topology: u32,
    /// Tables read in this recording: (table, slot count, contents).
    fresh_tables: crate::hash::Map<(u64, u32, u64), FreshTable>,
    /// Another number each time something changes in the recording that a repeated table read
    /// depends on (a barrier, a copy, a pipeline sync: [`State::changed`]); the dedupe in
    /// [`State::bind`] leaves out a table only when it was read at the same epoch.
    epoch: u64,
}

impl State {
    pub(crate) fn reset(&mut self, pipeline: This) {
        *self = State::default();
        self.pipeline = pipeline as usize;
    }

    /// The title's topology (rectangles decide which draws read their slots).
    pub(crate) fn set_topology(&mut self, topology: u32) {
        self.topology = topology;
    }

    pub(crate) fn set_pipeline(&mut self, pipeline: This) {
        self.pipeline = pipeline as usize;
    }

    pub(crate) fn set_heaps(&mut self, heaps: &[This]) {
        self.heaps = [(0, 0); 2];
        for &h in heaps {
            if !h.is_null() {
                let heap = crate::descriptor::heap(h);
                self.heaps[usize::from(heap.samplers())] = heap.range();
            }
        }
    }

    fn roots(&mut self, compute: bool) -> &mut Vec<Root> {
        if compute {
            &mut self.compute
        } else {
            &mut self.graphics
        }
    }

    pub(crate) fn set_table(&mut self, compute: bool, slot: u32, handle: u64) {
        set(self.roots(compute), slot, Root::Table(handle));
    }

    pub(crate) fn set_view(&mut self, compute: bool, slot: u32, address: u64) {
        let _ = address;
        set(self.roots(compute), slot, Root::View);
    }

    pub(crate) fn set_constants(&mut self, compute: bool, slot: u32, values: &[u32], offset: u32) {
        let roots = self.roots(compute);
        let s = slot as usize;
        if !matches!(roots.get(s), Some(Root::Constants(_))) {
            set(roots, slot, Root::Constants(Vec::new()));
        }
        if let Root::Constants(c) = &mut roots[s] {
            let end = offset as usize + values.len();
            if c.len() < end {
                c.resize(end, 0);
            }
            c[offset as usize..end].copy_from_slice(values);
        }
    }

    /// Something a repeated table read depends on changed (a barrier, a copy, a sync).
    pub(crate) fn changed(&mut self) {
        self.epoch += 1;
    }

    /// The slots the shaders of `p` read through tables go to vkback with the call (`record::Open::slot`), as the title's
    /// words now: each entry a program names; the whole range of a table with constant buffers, with the entries picked by
    /// root constants; the entries host words take the address of. Only slots of the title's heaps. A table with constant
    /// buffers this list read before with the same contents, since its last change, is left out.
    fn bind(&mut self, p: &HostPipeline, compute: bool) {
        let State { heaps, graphics, compute: computing, fresh_tables, epoch, .. } = self;
        let roots: &[Root] = if compute { computing } else { graphics };
        let table_of = |slot: u8| match roots.get(usize::from(slot)) {
            Some(&Root::Table(table)) => Some(table),
            _ => None,
        };
        let constant = |slot: u8, dword: u32| match roots.get(usize::from(slot)) {
            Some(Root::Constants(c)) => c.get(dword as usize).copied().unwrap_or(0),
            _ => {
                once!(slot, "a shader picks a view by a root constant the title did not set");
                0
            }
        };
        let bound = |at: &u64| heaps.iter().any(|h| (h.0..h.1).contains(at));
        // SAFETY: a descriptor slot in a title heap (`bound`).
        let words = |at: u64| unsafe { (at as *const [u32; 3]).read_unaligned() };
        crate::record::open(|open| {
            for stage in &p.stages {
                let reads = &stage.translated().reads;
                let single = |open: &mut crate::record::Open, &(slot, offset): &(u8, u32)| {
                    if let Some(at) = table_of(slot).map(|t| t + u64::from(offset)).filter(bound) {
                        open.slot(at, words(at));
                    }
                };
                reads.entries.iter().for_each(|e| single(open, e));
                for (slot, last, picked) in &reads.whole {
                    let Some(table) = table_of(*slot) else { continue };
                    let picked = picked.iter().map(|v| v.byte_offset.wrapping_add(constant(v.constant_slot, v.constant_dword) << v.shift) / 32);
                    let n = picked.fold(*last, u32::max) + 1;
                    if n > TABLE_MOST {
                        continue;
                    }
                    let slots = || (0..n).map(|k| table + u64::from(k) * 32).filter(bound).map(|at| (at, words(at)));
                    let (mut h, mut read) = (RecordHash::default(), 0);
                    for (_, w) in slots() {
                        h.add(w);
                        read += 1;
                    }
                    let key = (table, n, h.0);
                    if fresh_tables.get(&key).is_some_and(|f| f.epoch == *epoch && f.twin_free) {
                        open.left_out(read, slots());
                        continue;
                    }
                    // (`twin_free`: no entry acts on a depth twin, so a repeat may be left out, as a slot's may.)
                    let mut twin_free = true;
                    for (at, w) in slots() {
                        twin_free &= open.slot(at, w) || w[0] != crate::descriptor::VIEW_TAG;
                    }
                    fresh_tables.insert(key, FreshTable { twin_free, epoch: *epoch });
                }
                reads.addressed.iter().for_each(|e| single(open, e));
            }
        });
    }

    /// A draw (`mesh` false) or mesh dispatch: its slot reads, if the bound pipeline is one of
    /// that kind. False if it reads none.
    fn prepare_for(&mut self, mesh: bool) -> bool {
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        if p.compute || p.mesh != mesh {
            once!(mesh, "a draw or mesh dispatch with another kind of pipeline");
            return false;
        }
        if p.rects && self.topology != RECTANGLES {
            // Its geometry stage would turn each triangle into a rectangle.
            once!("a rectangle pipeline drawn with another topology");
        }
        self.bind(p, false);
        true
    }

    /// Whether the bound pipeline completes rectangles itself, in the
    /// geometry stage rectangle pipelines get (`HostPipeline::rects`).
    fn completes_rects(&self) -> bool {
        crate::pipeline::host_pipeline(self.pipeline as This).is_some_and(|p| p.rects)
    }

    pub(crate) fn draw(&mut self) {
        if self.prepare_for(false) {
            crate::record::count(crate::record::DRAWN);
        }
    }

    pub(crate) fn draw_indexed(&mut self) {
        // Indexed rectangles are drawn by the rectangle geometry stage alone: without it, the
        // draw reads no slots.
        let lost = self.topology == RECTANGLES && !self.completes_rects();
        if lost {
            once!("indexed rectangles without the rectangle stage: no slot reads");
        }
        if !lost && self.prepare_for(false) {
            crate::record::count(crate::record::DRAWN);
        }
    }

    pub(crate) fn dispatch(&mut self) {
        // The ray-tracing structure builder's dispatches read no slots here (`pipeline::of_builder`).
        if crate::pipeline::is_builder(self.pipeline as This) {
            return;
        }
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            once!(pipeline = format_args!("{:#x}", self.pipeline), "a dispatch without a pipeline: no slot reads");
            return;
        };
        if !p.compute {
            once!("a dispatch with a graphics pipeline");
            return;
        }
        self.bind(p, true);
        crate::record::count(crate::record::DISPATCHED);
    }

    pub(crate) fn dispatch_mesh(&mut self) {
        if self.prepare_for(true) {
            crate::record::count(crate::record::DRAWN);
        }
    }

    /// An indirect execution of `kind` (`list::execute_indirect`): its slot reads, if the bound
    /// pipeline is one of that kind. False if it reads none.
    pub(crate) fn execute_indirect(&mut self, kind: u32) -> bool {
        if crate::pipeline::is_builder(self.pipeline as This) {
            return false;
        }
        const DRAW: u32 = 0;
        const INDEXED: u32 = 1;
        const DISPATCH: u32 = 2;
        const MESH: u32 = 10;
        let Some(p) = crate::pipeline::host_pipeline(self.pipeline as This) else {
            return false;
        };
        // Indirect rectangles (the title's tiled lighting, 256 indirect draws a frame, makes
        // their corners from the vertex number) are completed by the pipeline's geometry stage.
        // In a pipeline without that stage, a rectangle with no per-vertex inputs still reads its
        // slots; one with vertex buffers does not.
        let made_rects = !p.rects && kind == DRAW && self.topology == RECTANGLES && !p.inputs.iter().any(|e| !e.per_instance);
        let matches_kind = match kind {
            DRAW | INDEXED => (self.topology != RECTANGLES || made_rects || p.rects) && !p.compute && !p.mesh,
            MESH => !p.compute && p.mesh,
            DISPATCH => p.compute,
            _ => false,
        };
        if !matches_kind {
            return false;
        }
        self.bind(p, kind == DISPATCH);
        if kind == DISPATCH {
            crate::record::count(crate::record::DISPATCHED);
        } else {
            crate::record::count(crate::record::DRAWN);
        }
        true
    }
}


/// A hash of records' words: 64 bits, two multiplications a record. (The
/// standard library's took 3 % of the recording threads' time.)
#[derive(Default)]
struct RecordHash(u64);

impl RecordHash {
    fn add(&mut self, [a, b, c]: [u32; 3]) {
        let fold = |x: u64, y: u64| {
            let p = u128::from(x) * u128::from(y);
            p as u64 ^ (p >> 64) as u64
        };
        let words = u64::from(a) << 32 | u64::from(b);
        let first = fold(self.0 ^ words ^ 0x2d35_8dcc_aa6c_78a5, 0x8bb8_4b93_962e_acc9 ^ u64::from(c));
        self.0 = fold(first ^ 0x4b33_a62e_d433_d4a3, 0x4d5a_2da5_1de1_aa47 ^ self.0.rotate_left(23)) ^ first;
    }
}

#[cfg(test)]
mod record_hash_tests {
    use super::RecordHash;

    #[test]
    fn records_that_differ_hash_apart() {
        let of = |records: &[[u32; 3]]| {
            let mut h = RecordHash::default();
            records.iter().for_each(|r| h.add(*r));
            h.0
        };
        let mut seen = std::collections::HashSet::new();
        // One record, one word or two of it different; runs of zeros; order.
        for a in 0..64u32 {
            for b in 0..64u32 {
                for c in [0, 1, 0x8000_0000, u32::MAX] {
                    assert!(seen.insert(of(&[[a, b, c]])));
                    assert!(seen.insert(of(&[[1, 2, 3], [a, b, c]])));
                    assert!(seen.insert(of(&[[a, b, c], [1, 2, 3], [0, 0, 0]])));
                }
            }
        }
        assert!(seen.insert(of(&[])));
        // (One record of zeros is among the above.)
        let zeros: Vec<u64> = (2..100).map(|n| of(&vec![[0; 3]; n])).collect();
        assert!(zeros.iter().all(|h| seen.insert(*h)));
    }
}
