//! Memory for code of ours that the title's `call` and `jmp rel32` can reach.

use crate::console_insn::{STUBS_LEN, near};
use windows_sys::Win32::System::Diagnostics::Debug::{IMAGE_RUNTIME_FUNCTION_ENTRY, RtlDeleteFunctionTable};
use windows_sys::Win32::System::Memory::{MEM_RELEASE, PAGE_EXECUTE_READ, VirtualFree, VirtualProtect};

/// One block near the title's code, filled piece by piece. Freed when dropped; [`Block::keep`]
/// keeps it for the rest of the process.
pub(super) struct Block {
    at: usize,
    used: usize,
    /// The function-table entries registered for code in the block.
    tables: Vec<usize>,
}

impl Block {
    /// A block within reach of a `rel32` at `code`.
    pub(super) fn near(code: usize) -> Option<Self> {
        near(code).map(|at| Self { at, used: 0, tables: Vec::new() })
    }

    /// Copies `bytes` into the block, 16-aligned: where they are now.
    pub(super) fn put(&mut self, bytes: &[u8]) -> Option<usize> {
        let end = self.used.checked_add(bytes.len()).filter(|&end| end <= STUBS_LEN)?;
        let at = self.at + self.used;
        // SAFETY: `used..end` of our own writable block, which nothing runs or reads yet.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        self.used = end.next_multiple_of(16);
        Some(at)
    }

    /// A jump to `to`, anywhere in memory: where the jump is. It leaves every register and the
    /// stack alone, so `to` sees the call exactly as the title made it.
    pub(super) fn jump(&mut self, to: usize) -> Option<usize> {
        let mut code = vec![0xff, 0x25, 0, 0, 0, 0]; // jmp [rip+0]
        code.extend((to as u64).to_le_bytes());
        self.put(&code)
    }

    /// Copies `code` into the block with its unwind information (`UNWIND_INFO`) and tells Windows
    /// about it, so a stack walk from inside `code` goes on to its callers: where the code is.
    pub(super) fn put_with_unwind(&mut self, code: &[u8], unwind: &[u8]) -> Option<usize> {
        use windows_sys::Win32::System::Diagnostics::Debug::RtlAddFunctionTable;
        let at = self.put(code)?;
        let unwind = self.put(unwind)?;
        let from_block = |at: usize| ((at - self.at) as u32).to_le_bytes();
        // RUNTIME_FUNCTION: begin, end, unwind information, each from the block's start.
        let entry = [from_block(at), from_block(at + code.len()), from_block(unwind)].concat();
        let table = self.put(&entry)?;
        // SAFETY: the entry describes the code and data just put there; both stay as long as the
        // entry is registered (`drop` takes it back first).
        if !unsafe { RtlAddFunctionTable(table as *const IMAGE_RUNTIME_FUNCTION_ENTRY, 1, self.at as u64) } {
            return None;
        }
        self.tables.push(table);
        Some(at)
    }

    /// Makes the block read-and-run only and keeps it for good.
    pub(super) fn keep(self) {
        let mut old = 0;
        // SAFETY: our own whole block; every piece is in place.
        if unsafe { VirtualProtect(self.at as _, STUBS_LEN, PAGE_EXECUTE_READ, &mut old) } == 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "title fixes: the block for our code stays writable");
        }
        std::mem::forget(self);
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        // SAFETY: our own entries and block; it is dropped only when nothing was pointed at it.
        unsafe {
            for table in &self.tables {
                RtlDeleteFunctionTable(*table as *const IMAGE_RUNTIME_FUNCTION_ENTRY);
            }
            VirtualFree(self.at as _, 0, MEM_RELEASE);
        }
    }
}
