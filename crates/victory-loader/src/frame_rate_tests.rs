use super::*;

fn sites() -> &'static FrameRate {
    victory_sites::BUILDS.iter().find_map(|b| b.frame_rate.as_ref()).expect("a build with a frame rate")
}

/// Made-up image bytes with the title's three stretches in place.
struct Image(Vec<u8>);

impl Image {
    fn new() -> Self {
        let end = sites().windows().iter().map(|w| w.rva + w.bytes.len()).max().unwrap();
        let mut image = vec![0; end];
        for w in sites().windows() {
            image[w.rva..][..w.bytes.len()].copy_from_slice(w.bytes);
        }
        Self(image)
    }

    fn base(&mut self) -> usize {
        self.0.as_mut_ptr() as usize
    }

    /// `lift` with the loader's own way to write.
    fn lift(&mut self, mode: Mode) -> Result<u32, String> {
        let (base, size) = (self.base(), self.0.len());
        // SAFETY: our own bytes, `size` of them, that nothing else uses.
        unsafe { lift(base, size, sites(), mode, |p| crate::hooks::apply(base, p)) }
    }

    /// Where the bytes differ from `other`'s: each place's offset and what is there now.
    fn changes(&self, other: &Self) -> Vec<(usize, Vec<u8>)> {
        sites()
            .windows()
            .iter()
            .filter_map(|w| {
                let of = |i: &Self| i.0[w.rva..][..w.bytes.len()].to_vec();
                (of(self) != of(other)).then(|| (w.rva, of(self)))
            })
            .collect()
    }
}

/// A stretch as the title has it, with `new` over its first bytes.
fn with(w: &Window, new: &[u8]) -> (usize, Vec<u8>) {
    (w.rva, [new, &w.bytes[new.len()..]].concat())
}

#[test]
fn the_switch_takes_off_uncapped_and_rates_over_30() {
    let ask = |v: Option<&str>| FRAME_RATE.parse_raw(v.map(Into::into).ok_or(VarError::NotPresent));
    assert_eq!(ask(None), Ok(Mode::Title));
    assert_eq!(ask(Some("off")), Ok(Mode::Title));
    assert_eq!(ask(Some("uncapped")), Ok(Mode::Uncapped));
    assert_eq!(ask(Some("40")), Ok(Mode::Rate(40)));
    assert_eq!(ask(Some("240")), Ok(Mode::Rate(240)));
    assert!(ask(Some("")).is_err());
}

#[test]
fn the_loader_lifts_the_rates_that_the_start_script_puts_the_ring_on_for() {
    let mut seen = 0;
    for line in include_str!("../../../tools/frame-rate-values.txt").lines().filter(|l| !l.starts_with('#')) {
        let (kind, values) = line.split_once(' ').unwrap();
        for value in values.split(' ') {
            let mode = FRAME_RATE.parse_raw(Ok(value.into()));
            let right = match kind {
                "kept" => mode == Ok(Mode::Title),
                "lifted" => mode.as_ref().is_ok_and(|m| *m != Mode::Title),
                "diagnostics" => mode.is_ok() == cfg!(feature = "diagnostics"),
                "refused" => mode.is_err(),
                _ => panic!("{kind}"),
            };
            assert!(right, "{value:?} must be {kind}, but is {mode:?}");
            seen += 1;
        }
    }
    assert!(seen > 15, "only {seen} values");
}

#[test]
fn off_changes_no_byte() {
    let mut image = Image::new();
    assert!(image.lift(Mode::Title).is_err());
    assert_eq!(image.0, Image::new().0);
}

#[test]
fn a_rate_changes_all_three_places() {
    let f = sites();
    for (rate, read, interval) in [(40, [0xb8, 40, 0, 0, 0, 0x90], 25_000), (60, [0xb8, 60, 0, 0, 0, 0x90], 16_667)] {
        let mut image = Image::new();
        assert_eq!(image.lift(Mode::Rate(rate)), Ok(interval));
        let step = [0xb8, 0xe8, 0x03, 0, 0, 0xeb, 0x0d];
        let expected = [with(&f.reads[0], &read), with(&f.reads[1], &read), with(&f.step, &step)];
        assert_eq!(image.changes(&Image::new()), expected, "{rate}");
    }
}

#[test]
fn uncapped_changes_the_shortest_step_only() {
    let mut image = Image::new();
    assert_eq!(image.lift(Mode::Uncapped), Ok(4_167), "240 a second at most, also on the start screens");
    assert_eq!(image.changes(&Image::new()), [with(&sites().step, &[0xb8, 0xe8, 0x03, 0, 0, 0xeb, 0x0d])]);
}

#[cfg(feature = "diagnostics")]
#[test]
fn the_clock_alone_changes_no_byte() {
    let mut image = Image::new();
    assert_eq!(image.lift(Mode::ClockOnly), Ok(25_000));
    assert_eq!(image.0, Image::new().0);
}

/// `jmp` is the last of the new code, and what it goes to is `vcvtsi2ss xmm0, xmm0, rax`.
#[test]
fn the_new_step_code_jumps_to_the_conversion() {
    let w = &sites().step;
    let to = STEP_CODE.len() + usize::from(STEP_CODE[STEP_CODE.len() - 1]);
    assert_eq!(w.rva + to, 0x2241fef);
    assert_eq!(w.bytes[to..], [0xc4, 0xe1, 0xfa, 0x2a, 0xc0]);
}

/// Any of the compared bytes: every mode refuses, also at a place it would not change.
#[test]
fn one_other_byte_anywhere_changes_nothing() {
    let modes = [
        Mode::Rate(40),
        Mode::Uncapped,
        #[cfg(feature = "diagnostics")]
        Mode::ClockOnly,
    ];
    let mut image = Image::new();
    for mode in modes {
        for w in sites().windows() {
            for at in w.rva..w.rva + w.bytes.len() {
                image.0[at] ^= 1;
                assert!(image.lift(mode).is_err(), "{mode:?}, {at:#x}");
                image.0[at] ^= 1;
            }
        }
    }
    assert!(image.0 == Image::new().0);
}

#[test]
fn a_place_outside_the_image_changes_nothing() {
    let mut image = Image::new();
    let (base, size) = (image.base(), image.0.len());
    // SAFETY: as in `Image::lift`, with one byte less.
    let done = unsafe { lift(base, size - 1, sites(), Mode::Uncapped, |p| crate::hooks::apply(base, p)) };
    assert!(done.unwrap_err().contains("outside"));
    assert!(image.0 == Image::new().0);
}

/// `lift` with a write that fails from the `first`th on, `failing` times.
fn lift_with_failing_writes(image: &mut Image, first: usize, failing: usize) -> Result<u32, String> {
    let (base, size) = (image.base(), image.0.len());
    let mut n = 0;
    let write = |p: &Patch| {
        n += 1;
        // SAFETY: as in `Image::lift`.
        !(first..first + failing).contains(&n) && unsafe { crate::hooks::apply(base, p) }
    };
    // SAFETY: as in `Image::lift`.
    unsafe { lift(base, size, sites(), Mode::Rate(40), write) }
}

#[test]
fn a_failed_write_puts_the_earlier_ones_back() {
    for first in 1..=3 {
        let mut image = Image::new();
        assert!(lift_with_failing_writes(&mut image, first, 1).is_err(), "write {first}");
        assert!(image.0 == Image::new().0, "write {first}");
    }
}

#[test]
#[should_panic(expected = "stays changed without the rest")]
fn a_place_that_cannot_be_put_back_stops_the_start() {
    let _ = lift_with_failing_writes(&mut Image::new(), 3, 2);
}

#[test]
fn the_clock_line_reads_each_clock_at_its_place() {
    static F: FrameRate = FrameRate {
        reads: [Window { what: "", rva: 0, bytes: &[] }, Window { what: "", rva: 0, bytes: &[] }],
        step: Window { what: "", rva: 0, bytes: &[] },
        shortest_step: 0,
        game_timer: 8,
        unlimited_timer: 16,
        world_clock: 24,
    };
    let words: Vec<u32> = [0.025f32.to_bits(), 0, 100, 4, 90, 5].into_iter().chain(1..=8).collect();
    // Eight-byte aligned, as the title's timers are.
    let memory: Vec<u64> = words.chunks(2).map(|w| u64::from(w[0]) | u64::from(w[1]) << 32).collect();
    // SAFETY: all of `F`'s places are inside `memory`.
    let clocks = unsafe { Clocks::read(memory.as_ptr() as usize, &F) };
    let expected = Clocks { game: [100, 4], unlimited: [90, 5], world: [1, 2, 3, 4, 5, 6, 7, 8], shortest_step: 0.025 };
    assert_eq!(clocks, expected);
}

/// The title's own code, mapped but never started: what its rate function returns and how far its timer
/// goes in 40 frames of 25 ms, without the change and with it.
#[test]
fn the_titles_clock_follows_real_time_only_with_the_change() {
    const GET_SETTINGS: usize = 0x504c1b0;
    const STEP_RATE: usize = 0x2241fd0;
    const MOVE_TIMER: usize = 0x2226040;
    const SHORTEST_STEP_ON: usize = 0x7453cc0;
    const FLOOR: usize = 0x6847660;

    let Some(path) = std::env::var_os("VICTORY_TEST_TITLE_EXE") else {
        eprintln!("left out: VICTORY_TEST_TITLE_EXE does not name the title's executable");
        return;
    };
    let prepared = crate::prepare(&std::fs::read(path).unwrap()).unwrap();
    let f = victory_sites::build(&prepared.original_hash.to_hex()).and_then(|b| b.frame_rate.as_ref()).unwrap();
    // One folder for every run: a mapped file cannot be deleted, only written anew.
    let dir = std::env::temp_dir().join("victory-loader-title-tests");
    let loaded = crate::load(&prepared, &dir).unwrap();
    let base = loaded.base();

    // The title's settings, of which the function reads the frame rate: ours, with 30 in it.
    let mut settings = vec![0u32; 0x1000];
    settings[0x210 / 4] = 30;
    let mut code = vec![0x48, 0xb8]; // mov rax, imm64
    code.extend_from_slice(&(settings.as_ptr() as u64).to_le_bytes());
    code.push(0xc3); // ret
    // SAFETY: the title's code, which nothing runs.
    let now = unsafe { std::slice::from_raw_parts((base + GET_SETTINGS) as *const u8, code.len()) }.to_vec();
    // SAFETY: as above.
    assert!(unsafe { crate::hooks::apply(base, &Patch { what: "test", rva: GET_SETTINGS, expect: &now, new: &code }) });

    let seconds_game = || {
        // SAFETY: this build's functions with the arguments they take (docs/learnings/present.md): the first
        // calls only the settings function replaced above, the second none; the variables are the title's
        // writable data, used by this test only.
        unsafe {
            let step_rate: extern "system" fn() -> f32 = std::mem::transmute(base + STEP_RATE);
            let move_timer: extern "system" fn(*mut u32, f32, f32, u8) = std::mem::transmute(base + MOVE_TIMER);
            let rate = step_rate();
            ((base + f.shortest_step) as *mut f32).write(1.0 / rate);
            ((base + FLOOR) as *mut f32).write(1.0 / 3000.0);
            ((base + SHORTEST_STEP_ON) as *mut u8).write(1);
            let mut timer = [0u32; 8];
            (0..40).for_each(|_| move_timer(timer.as_mut_ptr(), 0.025, 1.0, 1));
            (rate, timer[0], timer[1])
        }
    };
    let (rate, stock_ms, steps) = seconds_game();
    assert_eq!((rate, steps), (30.0, 40));
    assert!((1332..=1334).contains(&stock_ms), "one second of 25 ms frames moved the game {stock_ms} ms");

    // SAFETY: the mapped executable, none of whose code runs.
    let done = unsafe { lift(base, loaded.info().size_of_image as usize, f, Mode::Rate(40), |p| crate::hooks::apply(base, p)) };
    assert_eq!(done, Ok(25_000));
    let (rate, ms, steps) = seconds_game();
    assert_eq!((rate, steps), (1000.0, 40));
    assert!((999..=1001).contains(&ms), "one second of 25 ms frames moved the game {ms} ms");
    eprintln!("ran on the title mapped from {}: {stock_ms} ms, then {ms} ms", dir.display());
}
