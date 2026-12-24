//! Windows-only Win32 FFI for host memory pressure (`GlobalMemoryStatusEx`) and
//! per-process WorkingSet (`K32GetProcessMemoryInfo`).
//!
//! Compiled only on `target_os = "windows"` and excluded from Linux mutation
//! runs in `.cargo/mutants.toml` (same platform-only FFI gap as `#14116`).
//! The cross-platform conversion arithmetic lives in `windows_pressure/mod.rs`
//! and remains measured on every host.

use super::raw_sample_from_windows_memory_status;
use crate::host_pressure::RawHostPressureSample;
use std::mem;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

/// Win32 `PROCESS_MEMORY_COUNTERS` layout from `<psapi.h>`.
/// All fields are required to preserve the exact Win32 ABI layout.
#[repr(C)]
#[allow(dead_code)]
struct ProcessMemoryCounters {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
extern "system" {
    fn K32GetProcessMemoryInfo(
        process: HANDLE,
        ppsmem_counters: *mut ProcessMemoryCounters,
        cb: u32,
    ) -> i32;
}

struct OwnedProcessHandle(HANDLE);

impl Drop for OwnedProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was opened by `OpenProcess` and is closed once on drop.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Collect host memory pressure via `GlobalMemoryStatusEx`.
pub(crate) fn collect_raw_host_pressure_windows() -> Option<RawHostPressureSample> {
    // SAFETY: `MEMORYSTATUSEX` is a POD struct with `dwLength` initialized
    // to `size_of::<MEMORYSTATUSEX>()` as required by Win32.
    let mut status: MEMORYSTATUSEX = unsafe { mem::zeroed() };
    status.dwLength = mem::size_of::<MEMORYSTATUSEX>() as u32;

    // SAFETY: `status` is valid and `dwLength` is set; no resources to free.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok == 0 {
        return None;
    }

    Some(raw_sample_from_windows_memory_status(
        status.dwMemoryLoad,
        status.ullTotalPhys,
        status.ullAvailPhys,
        status.ullTotalPageFile,
        status.ullAvailPageFile,
    ))
}

/// Query a process's WorkingSet size in bytes via `K32GetProcessMemoryInfo`.
pub(crate) fn process_working_set_windows(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }

    // SAFETY: `OpenProcess` returns a handle or null; wrapped in RAII guard
    // so `CloseHandle` always runs before returning.
    let raw_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw_handle.is_null() {
        return None;
    }
    let handle = OwnedProcessHandle(raw_handle);

    // SAFETY: `ProcessMemoryCounters` is a POD struct with `cb` set to its byte size.
    let mut counters: ProcessMemoryCounters = unsafe { mem::zeroed() };
    counters.cb = mem::size_of::<ProcessMemoryCounters>() as u32;

    // SAFETY: `handle.0` is a valid non-null process handle with
    // `PROCESS_QUERY_LIMITED_INFORMATION` and `counters` is writable for `counters.cb` bytes.
    let ok = unsafe { K32GetProcessMemoryInfo(handle.0, &mut counters, counters.cb) };
    if ok == 0 {
        return None;
    }

    Some(counters.working_set_size as u64)
}
