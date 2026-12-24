//! macOS kernel memory-pressure and per-process `phys_footprint` FFI sensors.
//!
//! Uses only public `libSystem` / XNU interfaces (ADR-020 compliant, zero extra
//! crate dependencies):
//! - `proc_pid_rusage(pid, RUSAGE_INFO_V0, ...)` for `ri_phys_footprint`
//! - `sysctlbyname("kern.memorystatus_vm_pressure_level")` (`1=Normal, 2=Warning, 4=Critical`)
//! - `sysctlbyname("vm.swapusage")` (`struct xsw_usage`)
//! - Mach `host_statistics64(mach_host_self(), HOST_VM_INFO64, ...)` (`struct vm_statistics64`)

use crate::host_pressure::RawHostPressureSample;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::mem::{self, MaybeUninit};
use std::ptr;

const RUSAGE_INFO_V0: c_int = 0;
const HOST_VM_INFO64: c_int = 4;
const KERN_SUCCESS: c_int = 0;

/// XNU `struct rusage_info_v0` from `<sys/resource.h>`.
/// All fields are required to preserve the exact 96-byte kernel ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(super) struct RusageInfoV0 {
    pub(super) ri_uuid: [u8; 16],
    pub(super) ri_user_time: u64,
    pub(super) ri_system_time: u64,
    pub(super) ri_pkg_idle_wkups: u64,
    pub(super) ri_interrupt_wkups: u64,
    pub(super) ri_pageins: u64,
    pub(super) ri_wired_size: u64,
    pub(super) ri_resident_size: u64,
    pub(super) ri_phys_footprint: u64,
    pub(super) ri_proc_start_abstime: u64,
    pub(super) ri_proc_exit_abstime: u64,
}

/// XNU `struct xsw_usage` from `<sys/sysctl.h>`.
/// All fields are required to preserve the exact 32-byte kernel ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(super) struct XswUsage {
    pub(super) xsu_total: u64,
    pub(super) xsu_avail: u64,
    pub(super) xsu_used: u64,
    pub(super) xsu_pagesize: u32,
    pub(super) xsu_encrypted: c_int,
}

/// Mach `struct vm_statistics64` from `<mach/vm_statistics.h>`.
/// All fields are required to preserve the exact 152-byte Mach ABI layout.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub(super) struct VmStatistics64 {
    pub(super) free_count: u32,
    pub(super) active_count: u32,
    pub(super) inactive_count: u32,
    pub(super) wire_count: u32,
    pub(super) zero_fill_count: u64,
    pub(super) reactivations: u64,
    pub(super) pageins: u64,
    pub(super) pageouts: u64,
    pub(super) faults: u64,
    pub(super) cow_faults: u64,
    pub(super) lookups: u64,
    pub(super) hits: u64,
    pub(super) purges: u64,
    pub(super) purgeable_count: u32,
    pub(super) speculative_count: u32,
    pub(super) decompressions: u64,
    pub(super) compressions: u64,
    pub(super) swapins: u64,
    pub(super) swapouts: u64,
    pub(super) compressor_page_count: u32,
    pub(super) throttled_count: u32,
    pub(super) external_page_count: u32,
    pub(super) internal_page_count: u32,
    pub(super) total_uncompressed_pages_in_compressor: u64,
}

const _: () = {
    assert!(mem::size_of::<RusageInfoV0>() == 96);
    assert!(mem::size_of::<XswUsage>() == 32);
    assert!(mem::size_of::<VmStatistics64>() == 152);
};

extern "C" {
    static mach_task_self_: u32;

    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;

    fn sysctlbyname(
        name: *const c_char,
        oldp: *mut c_void,
        oldlenp: *mut usize,
        newp: *const c_void,
        newlen: usize,
    ) -> c_int;

    fn mach_host_self() -> u32;

    fn mach_port_deallocate(task: u32, name: u32) -> c_int;

    fn host_statistics64(
        host_priv: u32,
        flavor: c_int,
        host_info_out: *mut c_int,
        host_info_out_cnt: *mut c_uint,
    ) -> c_int;
}

/// Query kernel `ri_phys_footprint` in bytes for `pid` via `proc_pid_rusage`.
/// Returns `None` if `pid` is invalid, exited, or inaccessible (`EPERM`).
#[mutants::skip]
pub(crate) fn process_phys_footprint_macos(pid: u32) -> Option<u64> {
    if pid == 0 || pid > i32::MAX as u32 {
        return None;
    }
    let mut info = MaybeUninit::<RusageInfoV0>::zeroed();
    // SAFETY: `info` is a stack-allocated, properly aligned `RusageInfoV0` buffer
    // matching `RUSAGE_INFO_V0`; `proc_pid_rusage` returns 0 on full initialization.
    let rc = unsafe {
        proc_pid_rusage(
            pid as c_int,
            RUSAGE_INFO_V0,
            info.as_mut_ptr().cast::<c_void>(),
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: `proc_pid_rusage` returned 0, guaranteeing `info` was initialized.
    let info = unsafe { info.assume_init() };
    Some(info.ri_phys_footprint)
}

#[mutants::skip]
fn read_sysctl_pod<T: Copy>(name: &CStr) -> Option<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let mut size = mem::size_of::<T>();
    // SAFETY: `name` is null-terminated, `value` holds `size` bytes, and
    // `newp` is null with `newlen = 0` for a read-only sysctl query.
    let rc = unsafe {
        sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast::<c_void>(),
            &mut size,
            ptr::null(),
            0,
        )
    };
    if rc != 0 || size != mem::size_of::<T>() {
        return None;
    }
    // SAFETY: kernel wrote exactly `size_of::<T>()` bytes into `value`.
    Some(unsafe { value.assume_init() })
}

#[mutants::skip]
fn read_vm_statistics64() -> Option<VmStatistics64> {
    let mut vm_stat = MaybeUninit::<VmStatistics64>::zeroed();
    let mut count = (mem::size_of::<VmStatistics64>() / mem::size_of::<c_int>()) as c_uint;
    // SAFETY: `mach_host_self` returns a host port send right that we release
    // with `mach_port_deallocate` immediately after `host_statistics64`.
    let rc = unsafe {
        let host = mach_host_self();
        let rc = host_statistics64(
            host,
            HOST_VM_INFO64,
            vm_stat.as_mut_ptr().cast::<c_int>(),
            &mut count,
        );
        let _ = mach_port_deallocate(mach_task_self_, host);
        rc
    };
    if rc != KERN_SUCCESS {
        return None;
    }
    // SAFETY: `host_statistics64` returned `KERN_SUCCESS`.
    Some(unsafe { vm_stat.assume_init() })
}

/// Collect a raw macOS host memory-pressure sample via Mach `host_statistics64`
/// and `sysctlbyname`.
#[mutants::skip]
pub(crate) fn collect_raw_host_pressure_macos() -> Option<RawHostPressureSample> {
    let total_memory_bytes = read_sysctl_pod::<u64>(c"hw.memsize")?;
    let default_page_size: u64 = if cfg!(target_arch = "aarch64") {
        16_384
    } else {
        4_096
    };
    let page_size = read_sysctl_pod::<u32>(c"hw.pagesize")
        .map(u64::from)
        .filter(|&ps| ps > 0)
        .unwrap_or(default_page_size);

    let vm_stat = read_vm_statistics64()?;
    let swap = read_sysctl_pod::<XswUsage>(c"vm.swapusage");
    let vm_pressure_level = read_sysctl_pod::<u32>(c"kern.memorystatus_vm_pressure_level");

    // Activity Monitor "Memory Used" = app memory (internal - purgeable) + wired + compressor.
    // Reclaimable file cache (`external_page_count`) remains part of available headroom so
    // benign file-cache growth never triggers false memory pressure.
    let app_pages = u64::from(
        vm_stat
            .internal_page_count
            .saturating_sub(vm_stat.purgeable_count),
    );
    let used_pages = app_pages
        .saturating_add(u64::from(vm_stat.wire_count))
        .saturating_add(u64::from(vm_stat.compressor_page_count));
    let phys_footprint_bytes = used_pages.saturating_mul(page_size).min(total_memory_bytes);
    let available_bytes = total_memory_bytes.saturating_sub(phys_footprint_bytes);

    let (swap_used_bytes, swap_total_bytes) =
        swap.map(|s| (s.xsu_used, s.xsu_total)).unwrap_or((0, 0));

    Some(RawHostPressureSample {
        total_memory_bytes,
        available_bytes,
        phys_footprint_bytes,
        swap_used_bytes,
        swap_total_bytes,
        cumulative_pageouts: vm_stat.pageouts,
        cumulative_swapouts: vm_stat.swapouts,
        cumulative_compressor_events: vm_stat.compressions.saturating_add(vm_stat.decompressions),
        vm_pressure_level,
        psi_some_avg10: None,
        psi_full_avg10: None,
    })
}
