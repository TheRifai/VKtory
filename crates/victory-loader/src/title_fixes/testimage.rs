//! A made-up title image for tests: reserved at its full size, with memory only where a test puts
//! bytes. No title data: what a test needs of the title's is `victory_sites`' short signatures.

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
};

pub(super) struct TestImage(usize);

impl TestImage {
    /// `size` bytes of address space with `parts` (offset, bytes) in place, readable, writable and
    /// executable.
    pub(super) fn new(size: usize, parts: &[(usize, &[u8])]) -> Self {
        // SAFETY: reserves fresh address space, freed on drop.
        let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(base != 0, "no address space for a test image of {size:#x}");
        let image = Self(base);
        for (at, bytes) in parts {
            assert!(at + bytes.len() <= size);
            image.memory(*at, bytes.len());
            image.write(*at, bytes);
        }
        image
    }

    /// Gives `len` bytes at `at` memory (zeroed where they had none).
    pub(super) fn memory(&self, at: usize, len: usize) {
        // SAFETY: inside our own reservation.
        let m = unsafe { VirtualAlloc((self.0 + at) as _, len, MEM_COMMIT, PAGE_EXECUTE_READWRITE) };
        assert!(!m.is_null(), "no memory at {at:#x}");
    }

    pub(super) fn base(&self) -> usize {
        self.0
    }

    /// The `len` bytes at `at`, zero where the image has no memory.
    pub(super) fn read(&self, at: usize, len: usize) -> Vec<u8> {
        const PAGE: usize = 0x1000;
        let mut out = vec![0u8; len];
        for page in (at / PAGE)..(at + len).div_ceil(PAGE) {
            let (from, to) = ((page * PAGE).max(at), ((page + 1) * PAGE).min(at + len));
            if self.has_memory(page * PAGE) {
                // SAFETY: inside one page of ours that has memory.
                let bytes = unsafe { std::slice::from_raw_parts((self.0 + from) as *const u8, to - from) };
                out[from - at..to - at].copy_from_slice(bytes);
            }
        }
        out
    }

    pub(super) fn write(&self, at: usize, bytes: &[u8]) {
        // SAFETY: the caller gave these bytes memory, and tests run no code of the image meanwhile.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.0 + at) as *mut u8, bytes.len()) };
    }

    fn has_memory(&self, at: usize) -> bool {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data, filled in by the call.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: asks about an address; `m` is big enough.
        let got = unsafe { VirtualQuery((self.0 + at) as _, &mut m, size_of_val(&m)) };
        got != 0 && m.State == MEM_COMMIT
    }
}

impl Drop for TestImage {
    fn drop(&mut self) {
        // SAFETY: our own reservation, whole.
        unsafe { VirtualFree(self.0 as _, 0, MEM_RELEASE) };
    }
}

/// A made-up image as large as a title's, with the stock bytes of one fix in place.
pub(super) fn with_stock_bytes(stock: &[(usize, &[u8])]) -> TestImage {
    TestImage::new(0xc00_0000, stock)
}

/// Where the `call rel32` at `rva` goes now.
pub(super) fn goes_to(base: usize, rva: usize) -> usize {
    // SAFETY: mapped bytes of a test image or of the mapped title.
    let now = unsafe { ((base + rva) as *const [u8; 5]).read_unaligned() };
    let [0xe8, a, b, c, d] = now else { panic!("{rva:#x}: no call: {now:x?}") };
    (base + rva + 5).wrapping_add_signed(i32::from_le_bytes([a, b, c, d]) as isize)
}

/// With one byte changed, first or last of any of the `stock` places, `install` (given the image's
/// base) must refuse and leave every place alone; with none changed it must change every place.
pub(super) fn refuses_every_changed_byte(
    stock: &[(usize, &[u8])],
    install: impl Fn(usize) -> Result<(), &'static str>,
) {
    for &(rva, bytes) in stock {
        for at in [rva, rva + bytes.len() - 1] {
            let image = with_stock_bytes(stock);
            image.write(at, &[0xcc]);
            assert!(install(image.base()).is_err(), "{at:#x} changed");
            for &(rva, bytes) in stock {
                let mut expected = bytes.to_vec();
                if (rva..rva + bytes.len()).contains(&at) {
                    expected[at - rva] = 0xcc;
                }
                assert_eq!(image.read(rva, bytes.len()), expected, "{rva:#x} was written, {at:#x} changed");
            }
        }
    }
    let image = with_stock_bytes(stock);
    assert_eq!(install(image.base()), Ok(()));
    assert!(stock.iter().all(|&(rva, bytes)| image.read(rva, bytes.len()) != bytes));
}

/// With the fix's switch not set, `start` (given the image's base) must report nothing and leave
/// every one of the `stock` places alone.
pub(super) fn off_writes_nothing(stock: &[(usize, &[u8])], start: impl Fn(usize) -> Option<super::report::Counts>) {
    let image = with_stock_bytes(stock);
    assert!(start(image.base()).is_none());
    for &(rva, bytes) in stock {
        assert_eq!(image.read(rva, bytes.len()), bytes, "{rva:#x} was written");
    }
}
