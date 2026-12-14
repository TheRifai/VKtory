//! List recording as the title's threads do it, from the list's methods to the events that go out: which slot reads go with
//! which call, and what it costs.

use crate::list::{self, state};
use crate::object::{S_OK, This, guid, slot};
use crate::record::{CALL, CREATE, Entry, GONE, MEMORY, SLOTS};
use crate::vklive::tap::Tap;
use crate::{descriptor, pipeline};
use victory_shader::emit::{USER_VIEW_ADDRESS, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{ResourceType, RootType, UsedResource};

const SLOT: u64 = 32;
/// A buffer of title memory and a view of it, as the title describes them (words of the two descriptions).
const BUFFER: [u32; 14] = [1, 0, 0, 0, 65536, 0, 1, 1, 1, 0, 1, 0, 1, 0];

fn used(kind: ResourceType, root: u8, index: u32) -> UsedResource {
    UsedResource { kind, root: RootType::Table, table_offset_dwords: 8 * index, lower_bound: index, stride: 0, dwords: 8, user_data: root, slot: root }
}

/// A shader-visible heap of `count` views.
fn heap(count: u32) -> This {
    let desc = [0u32, count, 1, 0, 0, 0, 0, 0];
    let iid = guid(0x8efb_471d, 0x616c, 0x4f49, [0x90, 0xf7, 0x12, 0x7b, 0xb7, 0x63, 0xfa, 0x51]);
    let mut out = std::ptr::null();
    assert_eq!(descriptor::create_heap(std::ptr::null(), desc.as_ptr().cast(), &iid, &mut out), S_OK);
    out
}

fn list() -> This {
    let iid = guid(0x5b16_0d0f, 0xac1b, 0x4185, [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55]);
    let mut out = std::ptr::null();
    assert_eq!(list::create_list(std::ptr::null(), 0, 0, std::ptr::dangling(), std::ptr::null(), &iid, &mut out), S_OK);
    out
}

/// Copies a view record as the title does, as bytes.
fn put(from: u64, to: u64) {
    // SAFETY: slots of the benchmark's own memory.
    unsafe { (to as *mut [u64; 4]).write((from as *const [u64; 4]).read()) };
}

/// A view of `BUFFER`s of 16-byte elements at `address`; `kind` makes the shape.
fn placed(kind: u32, address: u64, to: u64) {
    let desc = [0u32, 1, 0x1688, 0, 0, 0, 256 + kind, 16, 0, 0, address as u32, (address >> 32) as u32, 0, 0, 0, 0];
    descriptor::create_placed_srv(std::ptr::null(), &BUFFER, &desc, to);
}

fn constant(address: u64, to: u64) {
    descriptor::create_cbv(std::ptr::null(), &[address as u32, (address >> 32) as u32, 256, 0], to);
}

/// A list call as it went out, with what it read.
#[derive(Debug, PartialEq)]
struct Got {
    entry: Entry,
    /// Places in the heap of the slots that went with it.
    slots: Vec<u64>,
    targets: usize,
}

/// Whether the event is the creation of the object named `name`.
fn creates((kind, _, payload): &(u8, u64, Vec<u8>), name: [u8; 8]) -> bool {
    *kind == CREATE && payload.get(10..18) == Some(&name[..])
}

/// What went out since `object`, which is alive, was made. A freed object's address is given out again, and what came
/// before is the old one's (#107).
fn since_made(object: This, events: &[(u8, u64, Vec<u8>)]) -> &[(u8, u64, Vec<u8>)] {
    let name = (object as u64).to_le_bytes();
    &events[events.iter().rposition(|e| creates(e, name)).expect("made while tapped")..]
}

/// The calls of `list` among `events` (other tests' lists are among them too), and the slots and targets that came right
/// before each.
fn calls_of(list: This, start: u64, events: &[(u8, u64, Vec<u8>)]) -> Vec<Got> {
    let name = (list as u64).to_le_bytes();
    let (mut slots, mut targets, mut out) = (vec![], 0, vec![]);
    for (kind, _, payload) in since_made(list, events) {
        match *kind {
            SLOTS => slots.extend(payload.chunks_exact(20)),
            MEMORY if payload.len() == 48 => targets += 1,
            CALL => {
                let (slots, targets) = (std::mem::take(&mut slots), std::mem::take(&mut targets));
                if payload[2..10] == name {
                    let entry = Entry::from_u16(u16::from_le_bytes([payload[0], payload[1]])).unwrap();
                    let place = |s: &[u8]| (u64::from_le_bytes(s[..8].try_into().unwrap()) - start) / SLOT;
                    out.push(Got { entry, slots: slots.into_iter().map(place).collect(), targets });
                }
            }
            _ => {}
        }
    }
    out
}

/// A freed list's address is given out again: what was called on the old one is not the new one's (#107).
#[test]
fn a_lists_calls_start_at_its_creation() {
    let list = 0x1000 as This;
    let name = (list as u64).to_le_bytes();
    let call = |entry: Entry| (CALL, 0, [&(entry as u16).to_le_bytes()[..], &name].concat());
    let made = (CREATE, 0, [&[0; 10][..], &name].concat());
    let gone = (GONE, 0, name.to_vec());
    let got = calls_of(list, 0, &[made.clone(), call(Entry::ListClose), gone, made, call(Entry::ListReset)]);
    assert_eq!(got, [Got { entry: Entry::ListReset, slots: vec![], targets: 0 }]);
}

/// A heap of 64 constant buffer views, where it starts, and a list that has just been reset and has it bound.
fn ready() -> (This, u64, This) {
    let heap = heap(64);
    let start = slot::<extern "system" fn(This) -> u64>(heap, 0x48)(heap);
    (0..64).for_each(|i| constant(0x1000 + i * 256, start + i * SLOT));
    let list = list();
    list::reset(list, std::ptr::dangling(), std::ptr::null());
    state::heaps(list, 1, &heap);
    (heap, start, list)
}

/// The slots each dispatch of `list` read.
fn dispatches(list: This, start: u64, tap: &Tap) -> Vec<Vec<u64>> {
    list::close(list);
    calls_of(list, start, &tap.events()).into_iter().filter(|c| c.entry == Entry::Dispatch).map(|c| c.slots).collect()
}

#[test]
fn a_call_goes_out_with_the_slots_it_reads() {
    let tap = Tap::new();
    let (_heap, start, list) = ready();
    let textures = [0, 2].map(|k| used(ResourceType::Srv, 1, k));
    let constants = [0, 3].map(|k| used(ResourceType::Cbv, 0, k));
    let p = pipeline::reading(textures.into_iter().chain(constants).collect(), vec![], vec![]);
    list::set_pipeline(list, p);
    state::compute_table(list, 0, start + 8 * SLOT);
    state::compute_table(list, 1, start + 20 * SLOT);
    state::dispatch(list, 1, 1, 1);
    let target = [0u32; 32];
    list::clear_rtv(list, target.as_ptr() as u64, &[0.0; 4], 0, std::ptr::null());
    list::close(list);
    let got = calls_of(list, start, &tap.events());
    let call = |entry| Got { entry, slots: vec![], targets: 0 };
    // Textures by entry, the whole of a constant-buffer table.
    let expected = [
        call(Entry::ListReset),
        call(Entry::Heaps),
        call(Entry::SetPipeline),
        call(Entry::ComputeTable),
        call(Entry::ComputeTable),
        Got { entry: Entry::Dispatch, slots: vec![20, 22, 8, 9, 10, 11], targets: 0 },
        Got { entry: Entry::ClearRtv, slots: vec![], targets: 1 },
        call(Entry::ListClose),
    ];
    assert_eq!(got, expected);
}

/// A list's repeats change nothing in vkback and stay here: until the words change, the list is reset, or the view is one
/// vkback acts on at every read.
#[test]
fn a_slot_read_again_with_the_same_words_is_left_out() {
    let tap = Tap::new();
    let (_heap, start, list) = ready();
    let p = pipeline::reading(vec![used(ResourceType::Srv, 1, 0), used(ResourceType::Srv, 1, 1), used(ResourceType::Cbv, 0, 1)], vec![], vec![]);
    list::set_pipeline(list, p);
    // Slot 21 shows a texture of title memory, and slot 22 a buffer that does not start on four bytes.
    let texture = [3u32, 0, 0, 0, 64, 0, 64, 1, 1, 28, 1, 0, 0, 0];
    let desc = [28u32, 4, 0x1688, 0, 1, 0, 0, 0, 0, 0, 0x5000_0000, 1, 0, 0, 0, 0];
    descriptor::create_placed_srv(std::ptr::null(), &texture, &desc, start + 21 * SLOT);
    state::compute_table(list, 0, start + 8 * SLOT);
    state::compute_table(list, 1, start + 20 * SLOT);
    state::dispatch(list, 1, 1, 1);
    state::dispatch(list, 1, 1, 1);
    // Something else in the list changes nothing about it.
    list::copy_memory(list, 0x1000, 0x2000, 16, 0);
    state::dispatch(list, 1, 1, 1);
    constant(0x9000, start + 9 * SLOT);
    state::dispatch(list, 1, 1, 1);
    // A constant-buffer table with an entry to be seen at every read goes out whole.
    placed(0, 0x3_0000_0002, start + 8 * SLOT);
    state::dispatch(list, 1, 1, 1);
    state::dispatch(list, 1, 1, 1);
    list::close(list);
    list::reset(list, std::ptr::dangling(), p);
    state::heaps(list, 1, &_heap);
    state::compute_table(list, 0, start + 8 * SLOT);
    state::compute_table(list, 1, start + 20 * SLOT);
    state::dispatch(list, 1, 1, 1);
    assert_eq!(dispatches(list, start, &tap), [vec![20, 21, 8, 9], vec![21], vec![21], vec![21, 9], vec![21, 8], vec![21, 8], vec![20, 21, 8, 9]]);
}

#[test]
fn slots_picked_by_root_constants_and_by_address_are_read() {
    let tap = Tap::new();
    let (_heap, start, list) = ready();
    // Table 0 is read from its start to the entry constant 1 of parameter 3 picks: 4 slots and 2^5 bytes a step.
    let picked = RootIndexedView { table_slot: 0, constant_slot: 3, constant_dword: 1, byte_offset: 4 * 32, shift: 5 };
    let address = |dword| UserData { index: 0, slot: 1, root: RootType::Other(USER_VIEW_ADDRESS), dword };
    let p = pipeline::reading(vec![used(ResourceType::Cbv, 0, 1)], vec![picked], vec![address(16)]);
    list::set_pipeline(list, p);
    state::compute_table(list, 0, start);
    state::compute_table(list, 1, start + 40 * SLOT);
    state::compute_constants(list, 3, 2, [7u32, 2].as_ptr(), 0);
    state::dispatch(list, 1, 1, 1);
    state::compute_constant(list, 3, 4, 1);
    state::dispatch(list, 1, 1, 1);
    assert_eq!(dispatches(list, start, &tap), [vec![0, 1, 2, 3, 4, 5, 6, 42], vec![7, 8]]);
}

#[test]
fn only_slots_of_the_bound_heaps_are_read() {
    let tap = Tap::new();
    let (_heap, start, list) = ready();
    let other = heap(8);
    let elsewhere = slot::<extern "system" fn(This) -> u64>(other, 0x48)(other);
    constant(0x7000, elsewhere);
    let p = pipeline::reading(vec![used(ResourceType::Srv, 1, 0), used(ResourceType::Cbv, 0, 3)], vec![], vec![]);
    list::set_pipeline(list, p);
    state::compute_table(list, 1, elsewhere);
    // Its last two entries are past the heap's end.
    state::compute_table(list, 0, start + 62 * SLOT);
    state::dispatch(list, 1, 1, 1);
    assert_eq!(dispatches(list, start, &tap), [vec![62, 63]]);
}

/// One thread may go from list to list, and another thread go on with one: each list's calls go out in the order they were
/// made, and all of them before its close returns.
#[test]
fn lists_recorded_in_turns_keep_their_order() {
    let tap = Tap::new();
    let lists: Vec<usize> = (0..3).map(|_| list() as usize).collect();
    let each = |from: u32| lists.iter().enumerate().for_each(|(l, &list)| (from..from + 500).for_each(|i| list::state::stencil_ref(list as This, i * 4 + l as u32)));
    each(0);
    std::thread::scope(|s| s.spawn(|| each(500)).join().unwrap());
    each(1000);
    lists.iter().for_each(|&l| assert_eq!(list::close(l as This), S_OK));
    let events = tap.events();
    for (l, &list) in lists.iter().enumerate() {
        let calls: Vec<&[u8]> = since_made(list as This, &events).iter().filter(|(kind, _, p)| *kind == CALL && p[2..10] == (list as u64).to_le_bytes()).map(|e| &e.2[..]).collect();
        let values: Vec<u32> = calls.iter().filter(|p| p[..2] == (Entry::StencilRef as u16).to_le_bytes()).map(|p| u32::from_le_bytes(p[10..14].try_into().unwrap())).collect();
        assert_eq!(values, (0..1500).map(|i| i * 4 + l as u32).collect::<Vec<_>>());
        assert_eq!(calls.last().unwrap()[..2], (Entry::ListClose as u16).to_le_bytes());
    }
}

/// vkback finds an object a list call names by the call's number: made before it, gone after it.
#[test]
fn a_calls_number_lies_in_the_life_of_what_it_names() {
    let tap = Tap::new();
    let list = list();
    let heap = heap(8);
    // The heap is alive, so what was last made at its address is this one.
    let made = since_made(heap, &tap.events())[0].1;
    state::heaps(list, 1, &heap);
    assert_eq!(slot::<extern "system" fn(This) -> u32>(heap, 0x10)(heap), 0);
    list::close(list);
    let events = tap.events();
    let named = since_made(list, &events)
        .iter()
        .find(|(kind, _, p)| *kind == CALL && p[..2] == (Entry::Heaps as u16).to_le_bytes() && p[2..10] == (list as u64).to_le_bytes())
        .expect("went out")
        .1;
    // The heap's own end: the first after it was made (its address may be another object's before and after).
    let name = (heap as u64).to_le_bytes();
    let gone = events.iter().filter(|(kind, n, p)| *kind == GONE && p[..] == name && *n > made).map(|e| e.1).min().expect("went out");
    assert!(made <= named && named < gone, "{made} {named} {gone}");
}

// What recording costs the title's threads, by hand (it checks no time):
// `tools/proton-run.sh <test exe> --ignored --nocapture --test-threads=1 recording_costs`
//
// Shaped after the title in a busy street (2026-12-04, 12,000 draws and 4,000 dispatches a frame on five threads): four list
// calls a draw, a constant-buffer table written anew for each, textures that change with the material, and a table all draws
// share. Nothing is behind the event buffer here, so what the unix side does with a batch is not in it.

const DRAWS: usize = 3000;
const FRAMES: usize = 60;
const OWN: u32 = 6;
const TEXTURES: u32 = 6;
const SHARED: u32 = 30;
const MATERIALS: usize = 400;

fn frame(thread: u64, n: usize, list: This, heap: This, start: u64, scratch: &mut [[u64; 4]], pipelines: &[This]) {
    let at = |i: usize| scratch.as_ptr() as u64 + SLOT * i as u64;
    list::reset(list, std::ptr::dangling(), pipelines[0]);
    state::heaps(list, 1, &heap);
    let shared = start;
    let materials = start + SLOT * u64::from(SHARED);
    let own = materials + SLOT * (MATERIALS as u64 * u64::from(TEXTURES) + (DRAWS * n % (4 * DRAWS)) as u64 * u64::from(OWN));
    state::compute_table(list, 2, shared);
    for d in 0..DRAWS {
        if d % 4 == 0 {
            list::set_pipeline(list, pipelines[d / 4 % pipelines.len()]);
            state::compute_table(list, 1, materials + SLOT * ((d / 4 + n) % MATERIALS) as u64 * u64::from(TEXTURES));
        }
        let address = 0x10_0000_0000 + (thread << 32) + (n * DRAWS + d) as u64 * 4096;
        let table = own + SLOT * d as u64 * u64::from(OWN);
        for k in 0..u64::from(OWN) {
            if k < 2 {
                placed((d as u32 + k as u32) % 64, address + k * 256, at(k as usize));
            } else {
                constant(address + k * 256, at(k as usize));
            }
            put(at(k as usize), table + k * SLOT);
        }
        state::compute_table(list, 0, table);
        state::compute_constants(list, 3, 8, [d as u32; 8].as_ptr(), 0);
        state::dispatch(list, 1, 1, 1);
    }
    list::close(list);
}

#[test]
#[ignore = "measures, by hand"]
fn recording_costs() {
    let pipelines: Vec<This> = (0..8)
        .map(|_| {
            let own = (0..OWN).map(|k| used(ResourceType::Cbv, 0, k));
            let textures = (0..TEXTURES).map(|k| used(ResourceType::Srv, 1, k));
            let shared = [0, 3, SHARED - 1].into_iter().map(|k| used(ResourceType::Cbv, 2, k));
            pipeline::reading(own.chain(textures).chain(shared).collect(), vec![], vec![])
        })
        .collect();
    let a_thread = SHARED + MATERIALS as u32 * TEXTURES + (4 * DRAWS) as u32 * OWN;
    for threads in [1u64, 5] {
        let heap = heap(a_thread * threads as u32);
        let start = slot::<extern "system" fn(This) -> u64>(heap, 0x48)(heap);
        let (heap, pipelines) = (heap as usize, pipelines.iter().map(|&p| p as usize).collect::<Vec<_>>());
        let barrier = std::sync::Barrier::new(threads as usize);
        let took: Vec<f64> = std::thread::scope(|s| {
            let threads: Vec<_> = (0..threads)
                .map(|t| {
                    let (pipelines, barrier) = (&pipelines, &barrier);
                    s.spawn(move || {
                        let pipelines: Vec<This> = pipelines.iter().map(|&p| p as This).collect();
                        let start = start + t * u64::from(a_thread) * SLOT;
                        let mut scratch = vec![[0u64; 4]; 8];
                        for i in 0..u64::from(SHARED) {
                            constant((32 << 32) + i * 256, start + i * SLOT);
                        }
                        for i in 0..MATERIALS as u64 * u64::from(TEXTURES) {
                            placed((i % 300) as u32 + 64, 0x20_0000_0000 + i * 65536, start + (u64::from(SHARED) + i) * SLOT);
                        }
                        let list = list();
                        frame(t, 0, list, heap as This, start, &mut scratch, &pipelines);
                        barrier.wait();
                        let began = std::time::Instant::now();
                        for n in 1..=FRAMES {
                            frame(t, n, list, heap as This, start, &mut scratch, &pipelines);
                        }
                        began.elapsed().as_secs_f64()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mean = took.iter().sum::<f64>() / took.len() as f64;
        println!("{threads} threads: {:.0} ns a draw, {:.2} ms a frame of {DRAWS} draws a thread", mean * 1e9 / (FRAMES * DRAWS) as f64, mean * 1e3 / FRAMES as f64);
    }
}
