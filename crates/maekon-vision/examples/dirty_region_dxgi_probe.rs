//! Opt-in Windows DXGI Desktop Duplication metadata probe (#13680).
//!
//! Queries attached DXGI outputs and starts `DxgiDuplicationListener` briefly
//! under a synthetic permit to record interactive-session availability, output
//! geometry (`DesktopCoordinates` vs `DXGI_OUTDUPL_DESC`), dirty rectangle
//! format, and clean stop latency without reading pixels or window titles.

#[cfg(target_os = "windows")]
mod probe {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use maekon_core::error::CoreError;
    use maekon_core::ports::vision::{CaptureAccess, CaptureGuard, CapturePermit};
    use maekon_vision::dirty_region::windows::DxgiDuplicationListener;
    use maekon_vision::dirty_region::ChangeListener;
    use serde::Serialize;
    use windows::core::Interface;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, DXGI_ERROR_NOT_FOUND,
    };

    #[derive(Serialize)]
    struct DxgiOutputProbe {
        adapter_index: u32,
        output_index: u32,
        desktop_left: i32,
        desktop_top: i32,
        desktop_right: i32,
        desktop_bottom: i32,
        desktop_width: i32,
        desktop_height: i32,
        output_rotation: i32,
        duplication_result: String,
        duplicated_width: Option<u32>,
        duplicated_height: Option<u32>,
        duplicated_rotation: Option<i32>,
        one_to_one_geometry: Option<bool>,
    }

    #[derive(Serialize)]
    struct DxgiHostProbe {
        os: &'static str,
        arch: &'static str,
        attached_outputs: Vec<DxgiOutputProbe>,
        listener_started: bool,
        drain_polls: usize,
        drained_rect_count: usize,
        all_rects_valid_exclusive: bool,
        all_rects_within_virtual_desktop: bool,
        windows_changed_observed: bool,
        stopped_cleanly: bool,
        stop_wait_ms: u64,
    }

    struct AlwaysAllowGuard;
    impl CaptureGuard for AlwaysAllowGuard {
        fn check(&self, _access: CaptureAccess) -> Result<(), CoreError> {
            Ok(())
        }
    }

    pub fn run(json_out: Option<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
        let mut attached_outputs = Vec::new();
        let (mut v_left, mut v_top, mut v_right, mut v_bottom) =
            (i64::MAX, i64::MAX, i64::MIN, i64::MIN);

        // SAFETY: read-only DXGI adapter/output enumeration; no pixel surface is mapped.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
        for adapter_index in 0u32.. {
            // SAFETY: enumerating adapters by index until DXGI_ERROR_NOT_FOUND.
            let adapter = match unsafe { factory.EnumAdapters1(adapter_index) } {
                Ok(adapter) => adapter,
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error.into()),
            };
            let mut device = None;
            // SAFETY: creates a D3D11 device bound to this adapter for duplication probing.
            let device_result = unsafe {
                D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )
            };
            for output_index in 0u32.. {
                // SAFETY: enumerating outputs by index until DXGI_ERROR_NOT_FOUND.
                let output = match unsafe { adapter.EnumOutputs(output_index) } {
                    Ok(output) => output,
                    Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(error) => return Err(error.into()),
                };
                // SAFETY: GetDesc writes into a returned struct only.
                let desc = unsafe { output.GetDesc() }?;
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let coords = desc.DesktopCoordinates;
                v_left = v_left.min(i64::from(coords.left));
                v_top = v_top.min(i64::from(coords.top));
                v_right = v_right.max(i64::from(coords.right));
                v_bottom = v_bottom.max(i64::from(coords.bottom));
                let desktop_width = coords.right - coords.left;
                let desktop_height = coords.bottom - coords.top;

                let (
                    duplication_result,
                    duplicated_width,
                    duplicated_height,
                    duplicated_rotation,
                    one_to_one,
                ) = match (&device_result, &device, output.cast::<IDXGIOutput1>()) {
                    (Ok(()), Some(dev), Ok(out1)) => {
                        // SAFETY: `dev` lives across DuplicateOutput and GetDesc.
                        match unsafe { out1.DuplicateOutput(dev) } {
                            Ok(dupl) => {
                                // SAFETY: GetDesc returns metadata only.
                                let mode = unsafe { dupl.GetDesc() };
                                let mw = mode.ModeDesc.Width;
                                let mh = mode.ModeDesc.Height;
                                let rot = mode.Rotation.0;
                                let exact = (rot == 0 || rot == 1)
                                    && i64::from(mw) == i64::from(desktop_width)
                                    && i64::from(mh) == i64::from(desktop_height);
                                ("ok".to_string(), Some(mw), Some(mh), Some(rot), Some(exact))
                            }
                            Err(error) => (
                                format!("err:0x{:08X} ({error})", error.code().0 as u32),
                                None,
                                None,
                                None,
                                None,
                            ),
                        }
                    }
                    (Err(error), _, _) => (
                        format!("d3d11_err:0x{:08X}", error.code().0 as u32),
                        None,
                        None,
                        None,
                        None,
                    ),
                    _ => ("unavailable".to_string(), None, None, None, None),
                };

                attached_outputs.push(DxgiOutputProbe {
                    adapter_index,
                    output_index,
                    desktop_left: coords.left,
                    desktop_top: coords.top,
                    desktop_right: coords.right,
                    desktop_bottom: coords.bottom,
                    desktop_width,
                    desktop_height,
                    output_rotation: desc.Rotation.0,
                    duplication_result,
                    duplicated_width,
                    duplicated_height,
                    duplicated_rotation,
                    one_to_one_geometry: one_to_one,
                });
            }
        }

        let permit = CapturePermit::new(Arc::new(AlwaysAllowGuard));
        let mut listener_started = false;
        let mut drain_polls = 0usize;
        let mut drained_rect_count = 0usize;
        let mut all_rects_valid_exclusive = true;
        let mut all_rects_within_virtual_desktop = true;
        let mut windows_changed_observed = false;
        let mut stopped_cleanly = false;
        let mut stop_wait_ms = 0u64;

        if let Some(listener) = DxgiDuplicationListener::start(permit) {
            listener_started = true;
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(40));
                drain_polls += 1;
                if let Ok(changes) = listener.drain() {
                    windows_changed_observed |= changes.windows_changed;
                    drained_rect_count += changes.rects.len();
                    for rect in &changes.rects {
                        if rect.left >= rect.right || rect.top >= rect.bottom {
                            all_rects_valid_exclusive = false;
                        }
                        if v_left <= v_right
                            && (rect.left < v_left
                                || rect.top < v_top
                                || rect.right > v_right
                                || rect.bottom > v_bottom)
                        {
                            all_rects_within_virtual_desktop = false;
                        }
                    }
                }
            }
            let stop_start = Instant::now();
            listener.stop();
            let deadline = Instant::now() + Duration::from_millis(500);
            while !listener.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            stopped_cleanly = listener.is_finished();
            stop_wait_ms = stop_start.elapsed().as_millis() as u64;
        }

        let report = DxgiHostProbe {
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            attached_outputs,
            listener_started,
            drain_polls,
            drained_rect_count,
            all_rects_valid_exclusive,
            all_rects_within_virtual_desktop,
            windows_changed_observed,
            stopped_cleanly,
            stop_wait_ms,
        };
        let serialized = serde_json::to_string_pretty(&report)?;
        if let Some(path) = json_out {
            std::fs::write(path, &serialized)?;
        }
        println!("{serialized}");
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut json_out = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json-out" => {
                let path = args.next().ok_or("missing path after --json-out")?;
                json_out = Some(std::path::PathBuf::from(path));
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        probe::run(json_out)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = json_out;
        Err("DXGI Desktop Duplication probe is only supported on Windows".into())
    }
}
