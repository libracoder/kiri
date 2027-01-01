//! Guest physical memory management and live host page reclaim (macOS HVF and Linux KVM).

use std::ffi::c_void;
use std::io;
use std::os::fd::AsRawFd;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
#[cfg(target_os = "macos")]
use std::time::Duration;

#[cfg(target_os = "macos")]
use super::ffi::{
    HV_ALLOCATE_DEFAULT, HV_MEMORY_EXEC, HV_MEMORY_READ, HV_MEMORY_WRITE, MADV_FREE, MADV_FREE_REUSABLE,
    hv_err, hv_return_t, hv_vm_allocate, hv_vm_deallocate, hv_vm_map, hv_vm_unmap,
};

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub const RAM_BASE: u64 = 0x8000_0000;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub const RAM_BASE: u64 = 0x0;

/// On x86_64 KVM, guest RAM above 3 GiB is placed at 4 GiB so the standard
/// `[0xc000_0000, 0x1_0000_0000)` 32-bit MMIO/PCI/IOAPIC hole stays clear.
pub const X86_LOW_MEM_LIMIT: u64 = 0xc000_0000;
pub const X86_HIGH_MEM_BASE: u64 = 0x1_0000_0000;

#[cfg(target_os = "macos")]
pub const HOST_PAGE_SIZE: usize = 16384;
#[cfg(not(target_os = "macos"))]
pub const HOST_PAGE_SIZE: usize = 4096;

#[cfg(target_os = "macos")]
pub const DEFAULT_RECLAIM_MODE: ReclaimMode = ReclaimMode::UnmapFree;
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_RECLAIM_MODE: ReclaimMode = ReclaimMode::MadvDontNeed;

#[cfg(target_os = "macos")]
const REMAP_RETRIES: usize = 3;

#[inline]
pub fn host_page_size() -> usize {
    #[cfg(target_os = "macos")]
    {
        HOST_PAGE_SIZE
    }
    #[cfg(not(target_os = "macos"))]
    {
        // SAFETY: sysconf(_SC_PAGESIZE) is thread-safe and returns > 0 on Linux.
        let ps = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if ps > 0 { (ps as usize).max(HOST_PAGE_SIZE) } else { HOST_PAGE_SIZE }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocKind {
    Mmap,
    HvAllocate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReclaimMode {
    None,
    MadvFree,
    MadvFreeReusable,
    UnmapReusable,
    UnmapFree,
    RemapZero,
    /// Linux KVM: `madvise(MADV_DONTNEED)` drops the host anonymous backing
    /// pages and notifies KVM MMU notifiers to zap EPT/stage-2 entries.
    MadvDontNeed,
}

#[derive(Debug)]
pub struct GuestMemory {
    base_ptr: *mut u8,
    size: usize,
    alloc_kind: AllocKind,
    reclaim_mode: ReclaimMode,
    /// True only when macOS `hv_vm_map` owns a stage-2 Hypervisor mapping.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    mapped: bool,
    /// Serializes `hv_vm_unmap` / host page reclaim / `hv_vm_map`.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    remap_lock: Mutex<()>,
    /// Set once if a reclaim unmap cannot be mapped back into the guest.
    fatal: OnceLock<String>,
    pub reclaimed_bytes: AtomicU64,
    pub reclaim_calls: AtomicU64,
    pub reclaim_errors: AtomicU64,
}

// SAFETY: `base_ptr` points to a fixed guest RAM allocation kept mapped for the
// lifetime of `GuestMemory`; guest vCPUs and device threads access guest RAM
// concurrently through shared-memory semantics.
unsafe impl Send for GuestMemory {}
unsafe impl Sync for GuestMemory {}

impl GuestMemory {
    #[cfg(target_os = "macos")]
    pub fn new(size_bytes: usize, alloc_kind: AllocKind, reclaim_mode: ReclaimMode) -> io::Result<Self> {
        let size = (size_bytes + HOST_PAGE_SIZE - 1) & !(HOST_PAGE_SIZE - 1);
        let base_ptr = match alloc_kind {
            AllocKind::Mmap => {
                // SAFETY: anonymous private mapping, 16 KiB aligned by macOS.
                let p = unsafe {
                    libc::mmap(
                        ptr::null_mut(),
                        size,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE | libc::MAP_ANON,
                        -1,
                        0,
                    )
                };
                if p == libc::MAP_FAILED {
                    return Err(io::Error::last_os_error());
                }
                p.cast::<u8>()
            }
            AllocKind::HvAllocate => {
                let mut p: *mut c_void = ptr::null_mut();
                // SAFETY: valid out-pointer; size is a multiple of HOST_PAGE_SIZE.
                hv_err("hv_vm_allocate", unsafe { hv_vm_allocate(&mut p, size, HV_ALLOCATE_DEFAULT) })?;
                p.cast::<u8>()
            }
        };

        let map_res = hv_err("hv_vm_map", unsafe {
            hv_vm_map(
                base_ptr.cast::<c_void>(),
                RAM_BASE,
                size,
                HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC,
            )
        });
        if let Err(e) = map_res {
            unsafe {
                match alloc_kind {
                    AllocKind::Mmap => {
                        libc::munmap(base_ptr.cast::<c_void>(), size);
                    }
                    AllocKind::HvAllocate => {
                        let _ = hv_vm_deallocate(base_ptr.cast::<c_void>(), size);
                    }
                }
            }
            return Err(e);
        }

        Ok(Self {
            base_ptr,
            size,
            alloc_kind,
            reclaim_mode,
            mapped: true,
            remap_lock: Mutex::new(()),
            fatal: OnceLock::new(),
            reclaimed_bytes: AtomicU64::new(0),
            reclaim_calls: AtomicU64::new(0),
            reclaim_errors: AtomicU64::new(0),
        })
    }

    #[cfg(target_os = "linux")]
    pub fn new_kvm(size_bytes: usize, reclaim_mode: ReclaimMode) -> io::Result<Self> {
        let page = host_page_size();
        let size = (size_bytes.checked_add(page - 1).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "guest memory size overflow")
        })?) & !(page - 1);
        if size == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "guest memory size must be > 0"));
        }
        // SAFETY: anonymous private mapping, page-aligned by Linux.
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            base_ptr: p.cast::<u8>(),
            size,
            alloc_kind: AllocKind::Mmap,
            reclaim_mode,
            mapped: false,
            remap_lock: Mutex::new(()),
            fatal: OnceLock::new(),
            reclaimed_bytes: AtomicU64::new(0),
            reclaim_calls: AtomicU64::new(0),
            reclaim_errors: AtomicU64::new(0),
        })
    }

    /// Returns `(slot, guest_phys_addr, userspace_addr, memory_size)` tuples
    /// ready to register with `KVM_SET_USER_MEMORY_REGION`.
    #[cfg(any(target_os = "linux", test))]
    pub fn kvm_regions(&self) -> Vec<(u32, u64, u64, u64)> {
        kvm_regions_for(self.base_ptr as u64, self.size, cfg!(all(target_os = "linux", target_arch = "x86_64")))
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(size_bytes: usize) -> Self {
        let page = host_page_size();
        let size = (size_bytes + page - 1) & !(page - 1);
        // SAFETY: anonymous private mapping for host-only unit tests (no hv_vm_map).
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED, "mmap failed in GuestMemory::new_for_test");
        Self {
            base_ptr: p.cast::<u8>(),
            size,
            alloc_kind: AllocKind::Mmap,
            reclaim_mode: ReclaimMode::None,
            mapped: false,
            remap_lock: Mutex::new(()),
            fatal: OnceLock::new(),
            reclaimed_bytes: AtomicU64::new(0),
            reclaim_calls: AtomicU64::new(0),
            reclaim_errors: AtomicU64::new(0),
        }
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn base_addr(&self) -> usize {
        self.base_ptr as usize
    }

    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal.get().map(String::as_str)
    }

    #[inline]
    pub fn contains_ipa(&self, ipa: u64) -> bool {
        ipa_in_ram(ipa, self.size)
    }

    /// Waits for any in-flight `hv_vm_unmap` / `hv_vm_map` reclaim window to
    /// finish before classifying a guest RAM fault on another vCPU.
    pub fn wait_for_reclaim(&self) {
        let _g = self.remap_lock.lock().unwrap_or_else(|e| e.into_inner());
    }

    #[inline]
    pub fn gpa_to_ptr(&self, gpa: u64, len: usize) -> Option<*mut u8> {
        let off = gpa_to_offset(gpa, len, self.size)?;
        // SAFETY: `off..off + len` is strictly within `self.size`.
        Some(unsafe { self.base_ptr.add(off) })
    }

    pub fn write_bytes(&self, gpa: u64, data: &[u8]) -> io::Result<()> {
        let dst = self
            .gpa_to_ptr(gpa, data.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("guest write out of bounds: {gpa:#x}+{}", data.len())))?;
        // SAFETY: bounds checked above; `data` does not overlap guest RAM.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len()) };
        Ok(())
    }

    /// Reads `len` bytes from `file` starting at `offset` directly into guest
    /// physical memory at `gpa` via `pread(2)`, avoiding an intermediate heap
    /// `Vec<u8>` and without constructing `&mut [u8]` from `&self`.
    pub fn read_from_file(&self, gpa: u64, file: &std::fs::File, offset: u64, len: usize) -> io::Result<()> {
        let dst = self
            .gpa_to_ptr(gpa, len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("guest write out of bounds: {gpa:#x}+{len}")))?;
        let fd = file.as_raw_fd();
        let mut done = 0usize;
        while done < len {
            let cur_off = offset
                .checked_add(done as u64)
                .and_then(|v| libc::off_t::try_from(v).ok())
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "file offset overflow"))?;
            let rem = len - done;
            // SAFETY: `gpa_to_ptr(gpa, len)` verified `dst..dst + len` is inside
            // guest RAM; writing directly via `pread` avoids creating `&mut [u8]`.
            let n = unsafe { libc::pread(fd, dst.add(done).cast::<c_void>(), rem, cur_off) };
            if n > 0 {
                done += n as usize;
            } else if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("short file read at offset {cur_off}: expected {len} bytes, got {done}"),
                ));
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
        }
        Ok(())
    }

    pub fn read_bytes(&self, gpa: u64, out: &mut [u8]) -> io::Result<()> {
        let src = self
            .gpa_to_ptr(gpa, out.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("guest read out of bounds: {gpa:#x}+{}", out.len())))?;
        // SAFETY: bounds checked above.
        unsafe { ptr::copy_nonoverlapping(src, out.as_mut_ptr(), out.len()) };
        Ok(())
    }

    pub fn read_u16(&self, gpa: u64) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_bytes(gpa, &mut b).ok()?;
        Some(u16::from_le_bytes(b))
    }

    pub fn write_u16(&self, gpa: u64, v: u16) -> Option<()> {
        self.write_bytes(gpa, &v.to_le_bytes()).ok()
    }

    pub fn read_u32(&self, gpa: u64) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_bytes(gpa, &mut b).ok()?;
        Some(u32::from_le_bytes(b))
    }

    pub fn write_u32(&self, gpa: u64, v: u32) -> Option<()> {
        self.write_bytes(gpa, &v.to_le_bytes()).ok()
    }

    pub fn read_u64(&self, gpa: u64) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read_bytes(gpa, &mut b).ok()?;
        Some(u64::from_le_bytes(b))
    }

    #[cfg(target_os = "macos")]
    fn map_back(&self, hva: *mut c_void, aligned_gpa: u64, aligned_len: usize, mode: &str) -> bool {
        match remap_with_retries(|| unsafe {
            hv_vm_map(hva, aligned_gpa, aligned_len, HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC)
        }) {
            Ok(()) => true,
            Err(rc) => {
                let detail = hv_err("hv_vm_map", rc).unwrap_err();
                let _ = self.fatal.set(format!(
                    "failed to remap guest memory {aligned_gpa:#x}+{aligned_len:#x} during {mode} reclaim: {detail}"
                ));
                false
            }
        }
    }

    /// Reclaims a guest-reported free range `[gpa, gpa + len)` back to the host,
    /// trimming inward to host page boundaries so adjacent live pages are never
    /// touched.
    #[cfg(target_os = "macos")]
    pub fn reclaim(&self, gpa: u64, len: usize) {
        if self.reclaim_mode == ReclaimMode::None || len < HOST_PAGE_SIZE || self.fatal.get().is_some() {
            return;
        }
        let Some(off) = gpa_to_offset(gpa, len, self.size) else {
            return;
        };
        // Align inward to 16 KiB host page boundaries.
        let Some((aligned_start, aligned_len)) = align_inward(off, len, HOST_PAGE_SIZE) else {
            return;
        };
        // SAFETY: `aligned_start..aligned_end` is inside `self.size` and 16 KiB aligned.
        let hva = unsafe { self.base_ptr.add(aligned_start) }.cast::<c_void>();
        let aligned_gpa = RAM_BASE + aligned_start as u64;

        let ok = match self.reclaim_mode {
            ReclaimMode::None => true,
            ReclaimMode::MadvFree => unsafe { libc::madvise(hva, aligned_len, MADV_FREE) == 0 },
            ReclaimMode::MadvFreeReusable => unsafe { libc::madvise(hva, aligned_len, MADV_FREE_REUSABLE) == 0 },
            ReclaimMode::MadvDontNeed => unsafe { libc::madvise(hva, aligned_len, libc::MADV_DONTNEED) == 0 },
            ReclaimMode::UnmapReusable => {
                let _g = self.remap_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    if hv_vm_unmap(aligned_gpa, aligned_len) != 0 {
                        false
                    } else {
                        let advised = libc::madvise(hva, aligned_len, MADV_FREE_REUSABLE) == 0;
                        let mapped = self.map_back(hva, aligned_gpa, aligned_len, "unmap-reusable");
                        advised && mapped
                    }
                }
            }
            ReclaimMode::UnmapFree => {
                let _g = self.remap_lock.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    if hv_vm_unmap(aligned_gpa, aligned_len) != 0 {
                        false
                    } else {
                        // Call MADV_FREE one 16 KiB host page at a time: XNU's multi-page
                        // vm_object_deactivate_pages clears modified bits via the host pmap
                        // and skips pages dirtied only through the guest stage-2 pmap,
                        // whereas single-page calls clear the physical page's dirty bit.
                        let advised = advise_free_each_page(hva as usize, aligned_len, |page_addr, page_len| {
                            libc::madvise(page_addr as *mut c_void, page_len, MADV_FREE) == 0
                        });
                        let mapped = self.map_back(hva, aligned_gpa, aligned_len, "unmap-free");
                        advised && mapped
                    }
                }
            }
            ReclaimMode::RemapZero => {
                if self.alloc_kind != AllocKind::Mmap {
                    false
                } else {
                    let _g = self.remap_lock.lock().unwrap_or_else(|e| e.into_inner());
                    unsafe {
                        if hv_vm_unmap(aligned_gpa, aligned_len) != 0 {
                            false
                        } else {
                            let p = libc::mmap(
                                hva,
                                aligned_len,
                                libc::PROT_READ | libc::PROT_WRITE,
                                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_FIXED,
                                -1,
                                0,
                            );
                            if p == libc::MAP_FAILED {
                                let err = io::Error::last_os_error();
                                let _ = self.fatal.set(format!(
                                    "failed to remap host backing {aligned_gpa:#x}+{aligned_len:#x} during remap-zero reclaim: {err}"
                                ));
                                false
                            } else {
                                self.map_back(hva, aligned_gpa, aligned_len, "remap-zero")
                            }
                        }
                    }
                }
            }
        };

        if ok {
            self.reclaimed_bytes.fetch_add(aligned_len as u64, Ordering::Relaxed);
            self.reclaim_calls.fetch_add(1, Ordering::Relaxed);
        } else {
            self.reclaim_errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Reclaims a guest-reported free range `[gpa, gpa + len)` back to Linux
    /// via `madvise(MADV_DONTNEED)`, trimming inward to host page boundaries.
    #[cfg(not(target_os = "macos"))]
    pub fn reclaim(&self, gpa: u64, len: usize) {
        let page = host_page_size();
        if self.reclaim_mode == ReclaimMode::None || len < page || self.fatal.get().is_some() {
            return;
        }
        let Some(off) = gpa_to_offset(gpa, len, self.size) else {
            return;
        };
        let Some((aligned_start, aligned_len)) = align_inward(off, len, page) else {
            return;
        };
        // SAFETY: `aligned_start..aligned_start + aligned_len` is inside `self.size`
        // and aligned to the host page size.
        let hva = unsafe { self.base_ptr.add(aligned_start) }.cast::<c_void>();
        let ok = unsafe { libc::madvise(hva, aligned_len, libc::MADV_DONTNEED) == 0 };
        if ok {
            self.reclaimed_bytes.fetch_add(aligned_len as u64, Ordering::Relaxed);
            self.reclaim_calls.fetch_add(1, Ordering::Relaxed);
        } else {
            self.reclaim_errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[inline]
fn gpa_to_offset_arch(gpa: u64, len: usize, ram_size: usize, x86_hole: bool) -> Option<usize> {
    if x86_hole {
        let low_limit = X86_LOW_MEM_LIMIT;
        let low_len = (ram_size as u64).min(low_limit);
        let len_u64 = u64::try_from(len).ok()?;
        if gpa < low_limit {
            let end = gpa.checked_add(len_u64)?;
            if end > low_len {
                return None;
            }
            usize::try_from(gpa).ok()
        } else if gpa >= X86_HIGH_MEM_BASE {
            let high_len = (ram_size as u64).saturating_sub(low_limit);
            if high_len == 0 {
                return None;
            }
            let hi_off = gpa - X86_HIGH_MEM_BASE;
            let end = hi_off.checked_add(len_u64)?;
            if end > high_len {
                return None;
            }
            usize::try_from(low_limit.checked_add(hi_off)?).ok()
        } else {
            None
        }
    } else {
        let off = gpa.checked_sub(RAM_BASE)?;
        let off = usize::try_from(off).ok()?;
        let end = off.checked_add(len)?;
        (end <= ram_size).then_some(off)
    }
}

#[inline]
fn gpa_to_offset(gpa: u64, len: usize, ram_size: usize) -> Option<usize> {
    gpa_to_offset_arch(gpa, len, ram_size, cfg!(all(target_os = "linux", target_arch = "x86_64")))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn kvm_regions_for(base_hva: u64, ram_size: usize, x86_hole: bool) -> Vec<(u32, u64, u64, u64)> {
    let size = ram_size as u64;
    if x86_hole {
        let low = size.min(X86_LOW_MEM_LIMIT);
        let mut out = vec![(0u32, 0u64, base_hva, low)];
        if size > X86_LOW_MEM_LIMIT {
            let high = size - X86_LOW_MEM_LIMIT;
            out.push((1u32, X86_HIGH_MEM_BASE, base_hva + X86_LOW_MEM_LIMIT, high));
        }
        out
    } else {
        vec![(0u32, 0x8000_0000u64, base_hva, size)]
    }
}

/// Issues `advise` one `HOST_PAGE_SIZE` (16 KiB) page at a time across
/// `[base, base + len)` without coalescing into a multi-page call.
#[cfg(target_os = "macos")]
fn advise_free_each_page<F>(base: usize, len: usize, mut advise: F) -> bool
where
    F: FnMut(usize, usize) -> bool,
{
    let mut all_ok = true;
    for page_off in (0..len).step_by(HOST_PAGE_SIZE) {
        all_ok &= advise(base + page_off, HOST_PAGE_SIZE);
    }
    all_ok
}

/// Checks whether a guest physical address falls inside guest RAM.
#[inline]
pub fn ipa_in_ram(ipa: u64, ram_size: usize) -> bool {
    gpa_to_offset(ipa, 1, ram_size).is_some()
}

/// Retries `hv_vm_map` briefly after `hv_vm_unmap` in case of a transient failure.
#[cfg(target_os = "macos")]
fn remap_with_retries<F>(mut map_fn: F) -> Result<(), hv_return_t>
where
    F: FnMut() -> hv_return_t,
{
    let mut rc = 0;
    for attempt in 0..REMAP_RETRIES {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        rc = map_fn();
        if rc == 0 {
            return Ok(());
        }
    }
    Err(rc)
}

impl Drop for GuestMemory {
    fn drop(&mut self) {
        unsafe {
            #[cfg(target_os = "macos")]
            if self.mapped {
                let _ = hv_vm_unmap(RAM_BASE, self.size);
            }
            match self.alloc_kind {
                AllocKind::Mmap => {
                    libc::munmap(self.base_ptr.cast::<c_void>(), self.size);
                }
                AllocKind::HvAllocate => {
                    #[cfg(target_os = "macos")]
                    let _ = hv_vm_deallocate(self.base_ptr.cast::<c_void>(), self.size);
                }
            }
        }
    }
}

/// Trims `[off, off + len)` inward to multiples of `page_size` so host page
/// reclaim never touches adjacent live guest pages.
fn align_inward(off: usize, len: usize, page_size: usize) -> Option<(usize, usize)> {
    let end = off.checked_add(len)?;
    let start = (off.checked_add(page_size - 1)?) & !(page_size - 1);
    let end = end & !(page_size - 1);
    (end > start).then_some((start, end - start))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_inward_never_expands_past_guest_range() {
        // Exact 2 MiB block aligned to 16 KiB
        assert_eq!(align_inward(0x20_0000, 0x20_0000, 16384), Some((0x20_0000, 0x20_0000)));
        // Unaligned 4 KiB-offset 32 KiB range -> trims to the single enclosed 16 KiB page
        assert_eq!(align_inward(4096, 32768, 16384), Some((16384, 16384)));
        // Range smaller than one full enclosed 16 KiB host page -> None
        assert_eq!(align_inward(4096, 16384, 16384), None);
        assert_eq!(align_inward(0, 12288, 16384), None);
    }

    #[test]
    fn kvm_x86_hole_splits_ram_above_3gib_and_rejects_mmio_hole() {
        // 1 GiB fits in slot 0 below the 3 GiB MMIO hole.
        assert_eq!(kvm_regions_for(0x7000_0000, 1 << 30, true), vec![(0, 0, 0x7000_0000, 1 << 30)]);
        // 4 GiB splits into 3 GiB low RAM (slot 0) + 1 GiB high RAM at 4 GiB (slot 1).
        let ram_4g = 4usize << 30;
        assert_eq!(
            kvm_regions_for(0x1_0000_0000, ram_4g, true),
            vec![
                (0, 0, 0x1_0000_0000, X86_LOW_MEM_LIMIT),
                (1, X86_HIGH_MEM_BASE, 0x1_0000_0000 + X86_LOW_MEM_LIMIT, 1 << 30),
            ]
        );
        // Low RAM valid, straddling 3 GiB rejected, MMIO hole rejected, high RAM mapped after 3 GiB.
        assert_eq!(gpa_to_offset_arch(0x1000, 4096, ram_4g, true), Some(0x1000));
        assert_eq!(gpa_to_offset_arch(X86_LOW_MEM_LIMIT - 4, 8, ram_4g, true), None);
        assert_eq!(gpa_to_offset_arch(X86_LOW_MEM_LIMIT, 4, ram_4g, true), None);
        assert_eq!(gpa_to_offset_arch(0xd000_0000, 4, ram_4g, true), None);
        assert_eq!(gpa_to_offset_arch(X86_HIGH_MEM_BASE, 4096, ram_4g, true), Some(X86_LOW_MEM_LIMIT as usize));
        assert_eq!(gpa_to_offset_arch(X86_HIGH_MEM_BASE + (1 << 30), 4, ram_4g, true), None);
        // Zero-length access at 4 GiB must fail when RAM <= 3 GiB (no high slot).
        assert_eq!(gpa_to_offset_arch(X86_HIGH_MEM_BASE, 0, 1 << 30, true), None);
        assert_eq!(gpa_to_offset_arch(X86_HIGH_MEM_BASE, 0, 3 << 30, true), None);
        // ARM64 uses single contiguous slot at 0x8000_0000.
        assert_eq!(kvm_regions_for(0x2_0000_0000, ram_4g, false), vec![(0, 0x8000_0000, 0x2_0000_0000, ram_4g as u64)]);
    }

    #[test]
    fn read_from_file_enforces_bounds_eof_and_zero_length() {
        let dir = std::env::temp_dir().join(format!("kiri-mem-read-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blob.bin");
        let payload: Vec<u8> = (0u8..=255).cycle().take(8192).collect();
        std::fs::write(&path, &payload).unwrap();
        let f = std::fs::File::open(&path).unwrap();

        let mem = GuestMemory::new_for_test(64 * 1024);
        // Valid offset read into guest RAM.
        mem.read_from_file(RAM_BASE + 4096, &f, 1024, 4096).unwrap();
        let mut got = vec![0u8; 4096];
        mem.read_bytes(RAM_BASE + 4096, &mut got).unwrap();
        assert_eq!(got, &payload[1024..5120]);

        // Zero-length read inside RAM succeeds cleanly.
        mem.read_from_file(RAM_BASE, &f, 0, 0).unwrap();

        // Short / truncated file returns UnexpectedEof.
        let eof = mem.read_from_file(RAM_BASE, &f, 4096, 8192).unwrap_err();
        assert_eq!(eof.kind(), io::ErrorKind::UnexpectedEof);

        // Out-of-bounds guest write returns InvalidInput.
        let oob = mem.read_from_file(RAM_BASE + 64 * 1024 - 16, &f, 0, 32).unwrap_err();
        assert_eq!(oob.kind(), io::ErrorKind::InvalidInput);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn remap_with_retries_recovers_transient_failure_and_reports_permanent_error() {
        let mut attempts = 0usize;
        let ok = remap_with_retries(|| {
            attempts += 1;
            if attempts < 3 { super::super::ffi::HV_BUSY } else { 0 }
        });
        assert_eq!(ok, Ok(()));
        assert_eq!(attempts, 3);

        let mut fail_attempts = 0usize;
        let err = remap_with_retries(|| {
            fail_attempts += 1;
            super::super::ffi::HV_NO_RESOURCES
        });
        assert_eq!(err, Err(super::super::ffi::HV_NO_RESOURCES));
        assert_eq!(fail_attempts, REMAP_RETRIES);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn advise_free_each_page_issues_one_call_per_host_page() {
        let base = 0x1_0000_0000usize;
        let mut calls = Vec::new();
        let ok = advise_free_each_page(base, HOST_PAGE_SIZE * 3, |addr, len| {
            calls.push((addr, len));
            true
        });
        assert!(ok);
        assert_eq!(
            calls,
            [
                (base, HOST_PAGE_SIZE),
                (base + HOST_PAGE_SIZE, HOST_PAGE_SIZE),
                (base + HOST_PAGE_SIZE * 2, HOST_PAGE_SIZE),
            ]
        );

        // A failure on one page still advises remaining pages and reports false.
        let mut count = 0usize;
        let partial = advise_free_each_page(base, HOST_PAGE_SIZE * 3, |_, _| {
            count += 1;
            count != 2
        });
        assert!(!partial);
        assert_eq!(count, 3);
        assert_eq!(DEFAULT_RECLAIM_MODE, ReclaimMode::UnmapFree);
    }
}
