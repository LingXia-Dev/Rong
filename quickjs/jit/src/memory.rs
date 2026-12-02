//! Code memory for macOS. Under the hardened runtime the kernel runs JIT code only from
//! `MAP_JIT` pages, which need the `com.apple.security.cs.allow-jit` entitlement; cranelift's own
//! providers `mprotect` ordinary pages to executable, and the process is killed with
//! `CODESIGNING / Invalid Page` the first time it calls one. On Apple silicon a `MAP_JIT` page is
//! either writable or executable for each thread, switched by [`WriteWindow`].

#![cfg(target_os = "macos")]

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::ModuleResult;
use std::io;

/// Code chunks are mapped at least this large, so many small functions share a mapping.
const CHUNK: usize = 256 * 1024;

#[cfg(target_arch = "aarch64")]
unsafe extern "C" {
    fn pthread_jit_write_protect_np(enabled: std::ffi::c_int);
    fn sys_icache_invalidate(start: *mut std::ffi::c_void, len: usize);
}

fn page_size() -> usize {
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
}

fn map_jit(len: usize) -> io::Result<*mut u8> {
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
            libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        Err(io::Error::last_os_error())
    } else {
        Ok(ptr.cast())
    }
}

/// Fails where this process may not map JIT code (hardened runtime without `allow-jit`), so
/// the runtime stays on the interpreter instead of being killed later.
pub(crate) fn probe() -> io::Result<()> {
    let len = page_size();
    let ptr = map_jit(len)?;
    unsafe { libc::munmap(ptr.cast(), len) };
    Ok(())
}

struct Chunk {
    ptr: *mut u8,
    len: usize,
}

/// Executable code in `MAP_JIT` chunks; data sections stay with cranelift's system provider.
/// Like cranelift's providers it leaks on drop, so compiled functions outlive the module unless
/// [`JITMemoryProvider::free_memory`] is called.
pub(crate) struct MapJitMemory {
    chunks: Vec<Chunk>,
    /// Bytes used in the last chunk.
    position: usize,
    /// Code written since the last finalize, whose instruction cache is not yet invalidated.
    unflushed: Vec<(*mut u8, usize)>,
    data: SystemMemoryProvider,
}

// The raw pointers name mappings this provider owns; the module using it is single-threaded.
unsafe impl Send for MapJitMemory {}

impl MapJitMemory {
    pub(crate) fn new() -> Self {
        Self {
            chunks: Vec::new(),
            position: 0,
            unflushed: Vec::new(),
            data: SystemMemoryProvider::new(),
        }
    }

    fn allocate_code(&mut self, size: usize, align: u64) -> io::Result<*mut u8> {
        let align = usize::try_from(align)
            .ok()
            .filter(|align| align.is_power_of_two() && *align <= page_size())
            .ok_or_else(|| io::Error::other(format!("unsupported code alignment {align}")))?;
        if let Some(chunk) = self.chunks.last() {
            let start = self.position.next_multiple_of(align);
            if start + size <= chunk.len {
                self.position = start + size;
                let ptr = unsafe { chunk.ptr.add(start) };
                self.unflushed.push((ptr, size));
                return Ok(ptr);
            }
        }
        let len = size.max(CHUNK).next_multiple_of(page_size());
        let ptr = map_jit(len)?;
        self.chunks.push(Chunk { ptr, len });
        self.position = size;
        self.unflushed.push((ptr, size));
        Ok(ptr)
    }
}

impl JITMemoryProvider for MapJitMemory {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        match kind {
            JITMemoryKind::Executable => self.allocate_code(size, align),
            kind => self.data.allocate(size, align, kind),
        }
    }

    unsafe fn free_memory(&mut self) {
        for chunk in self.chunks.drain(..) {
            unsafe { libc::munmap(chunk.ptr.cast(), chunk.len) };
        }
        self.position = 0;
        self.unflushed.clear();
        unsafe { self.data.free_memory() };
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        self.data.finalize(branch_protection)?;
        for (_ptr, _len) in self.unflushed.drain(..) {
            #[cfg(target_arch = "aarch64")]
            unsafe {
                sys_icache_invalidate(_ptr.cast(), _len)
            };
        }
        Ok(())
    }
}

/// Lets this thread write `MAP_JIT` pages until dropped, when they are executable again. While
/// it is open the thread must not run JIT code, so it spans only cranelift writing and linking.
pub(crate) struct WriteWindow(());

impl WriteWindow {
    pub(crate) fn open() -> Self {
        #[cfg(target_arch = "aarch64")]
        unsafe {
            pthread_jit_write_protect_np(0)
        };
        Self(())
    }
}

impl Drop for WriteWindow {
    fn drop(&mut self) {
        #[cfg(target_arch = "aarch64")]
        unsafe {
            pthread_jit_write_protect_np(1)
        };
    }
}
