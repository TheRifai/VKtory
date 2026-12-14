//! The title's executable, mapped but never started, for tests that call single functions of it.

use std::sync::OnceLock;

pub(super) struct RealTitle {
    pub(super) base: usize,
    pub(super) build: &'static victory_sites::Build,
}

impl RealTitle {
    /// Writes one of the title's variables.
    pub(super) fn write<T: Copy>(&self, rva: usize, value: T) {
        // SAFETY: `rva` is a variable of this build's writable data; the tests that use it do so
        // one at a time, and no title code runs otherwise.
        unsafe { ((self.base + rva) as *mut T).write_unaligned(value) };
    }

    /// Reads one of the title's variables.
    pub(super) fn read<T: Copy>(&self, rva: usize) -> T {
        // SAFETY: as in `write`.
        unsafe { ((self.base + rva) as *const T).read_unaligned() }
    }
}

/// The executable `VICTORY_TEST_TITLE_EXE` names, mapped once for all tests with no fix in it;
/// `None` (and a line that says so) when the variable is not set.
pub(super) fn get() -> Option<&'static RealTitle> {
    static TITLE: OnceLock<Option<RealTitle>> = OnceLock::new();
    TITLE
        .get_or_init(|| {
            let Some(path) = std::env::var_os("VICTORY_TEST_TITLE_EXE") else {
                eprintln!("left out: VICTORY_TEST_TITLE_EXE does not name the title's executable");
                return None;
            };
            let prepared = crate::prepare(&std::fs::read(path).unwrap()).unwrap();
            let build = victory_sites::build(&prepared.original_hash.to_hex()).expect("a build with facts");
            // One folder for every run: a mapped file cannot be deleted, only written anew.
            let dir = std::env::temp_dir().join("victory-loader-title-tests");
            let loaded = crate::load(&prepared, &dir).unwrap();
            let title = RealTitle { base: loaded.base(), build };
            assert_eq!(title.read::<[u8; 2]>(0), *b"MZ");
            Some(title)
        })
        .as_ref()
}
