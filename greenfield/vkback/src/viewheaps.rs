//! The title's shader-visible descriptor heaps: which there are, the primary one (the largest view heap, whose slots
//! have flat tables here and in live's slot cache), and the number of the slot at an address.

use crate::*;

pub(crate) struct Heap {
    pub(crate) kind: u32,
    pub(crate) start: u64,
    pub(crate) count: u32,
    /// When it was made (`Object::created`): tells it from a released heap that was at the same place.
    pub(crate) made: u64,
    /// An Execute brings every slot of it that the title changed (frame `Kind::DescriptorHeap::synced`).
    pub(crate) synced: bool,
}

impl VulkanBackend {
    /// The title made descriptor heap `obj`.
    pub(crate) fn heap_made(&mut self, obj: &Object) {
        let Kind::DescriptorHeap { kind, count, start, flags, synced } = obj.kind else { return };
        // Only shader-visible heaps own slots of the descriptor buffers (all of them share
        // its index space). A CPU-only heap's slots, written there, landed on the bound
        // heap's slots of the same index: heapsync/hs3-hs4, once every heap was made at its
        // creation (dozens of the title's staging heaps), culled the world's near geometry.
        if flags & 1 == 0 {
            return;
        }
        // Placed in title memory (`start`, only when victory-gpu's test says so:
        // `objects::placed_heap_start`), else victory-gpu's own memory, whose address it
        // notes with the creation.
        if let Some(s) = start.or(obj.addresses.first().copied()) {
            // A live heap whose range the new one overlaps (rule 32: two live heaps never
            // share memory; a released one is gone from `heaps`, `destroy_object`).
            let bytes = |k: u32, n: u32| u64::from(n) * if k == 0 { 32 } else { 16 };
            let end = s + bytes(kind, count);
            if let Some(o) = self.heaps.values().find(|h| h.start < end && s < h.start + bytes(h.kind, h.count)) {
                let ex = format!("new kind {kind} {s:#x}+{:#x}, live kind {} {:#x}+{:#x}", end - s, o.kind, o.start, bytes(o.kind, o.count));
                self.note("shader-visible descriptor heap made over a live one", || ex);
            }
            self.heaps.insert(obj.id, Heap { kind, start: s, count, made: obj.created, synced });
            self.rebuild_view_heaps();
            if kind == 0 && self.view_heaps.len() > 1 {
                let n = self.view_heaps.len();
                self.note("more than one shader-visible view heap at once (a write to one changes the others' slots of the same index)", || format!("{n}, the new one {s:#x}+{:#x}", end - s));
            }
        }
    }

    pub(crate) fn rebuild_view_heaps(&mut self) {
        let mut heaps: Vec<&Heap> = self.heaps.values().filter(|h| h.kind == 0).collect();
        // (Of two of one size the newer first: of two at one place, the older not released yet, its memory it is.)
        heaps.sort_unstable_by_key(|h| std::cmp::Reverse((h.count, h.made)));
        self.view_heaps = heaps.iter().map(|h| (h.start, h.start + u64::from(h.count) * 32)).collect();
        // Only while it is the only one: all view heaps share the descriptors by index, so with another one a slot need
        // not show what an Execute brought for it.
        self.primary_synced = match heaps[..] {
            [h] if h.synced => Some(h.made),
            _ => None,
        };
        self.primary_view_heap = self.view_heaps.first().copied().unwrap_or((0, 0));
        let (s, e) = self.primary_view_heap;
        self.view_addr.set_primary(s, e);
    }

    #[inline]
    pub(crate) fn primary_view_heap(&self) -> (u64, u64) {
        self.primary_view_heap
    }

    #[inline]
    pub(crate) fn slot_index(&self, addr: u64) -> Option<u32> {
        let (s, e) = self.primary_view_heap;
        if addr >= s && addr < e {
            return Some(((addr - s) >> 5) as u32);
        }
        self.view_heaps.get(1..)?.iter().find(|&&(s, e)| addr >= s && addr < e).map(|&(s, _)| ((addr - s) >> 5) as u32)
    }
}
