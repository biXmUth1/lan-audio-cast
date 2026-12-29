use anyhow::{Context, Result};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tracing::{info, warn};
use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia, ERole};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows_core::{interface, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR};

use super::devices::{get_default_render_device_id, list_audio_devices, ComGuard};
use super::DeviceKind;

/// CLSID_CPolicyConfigClient = {870af99c-171d-4f9e-af0d-e63df40c2bc9}
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Undocumented Windows Core Audio IPolicyConfig interface (Windows 7 through Windows 11).
/// Vtable layout verified:
/// 0..2: IUnknown
/// 3: GetMixFormat
/// 4: GetDeviceFormat
/// 5: ResetDeviceFormat
/// 6: SetDeviceFormat
/// 7: GetProcessingPeriod
/// 8: SetProcessingPeriod
/// 9: GetShareMode
/// 10: SetShareMode
/// 11: GetPropertyValue
/// 12: SetPropertyValue
/// 13: SetDefaultEndpoint
/// 14: SetEndpointVisibility
#[interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfig: IUnknown {
    fn get_mix_format(&self, device_id: PCWSTR, format: *mut *mut c_void) -> HRESULT;
    fn get_device_format(&self, device_id: PCWSTR, default: i32, format: *mut *mut c_void) -> HRESULT;
    fn reset_device_format(&self, device_id: PCWSTR) -> HRESULT;
    fn set_device_format(
        &self,
        device_id: PCWSTR,
        endpoint_format: *mut c_void,
        mix_format: *mut c_void,
    ) -> HRESULT;
    fn get_processing_period(
        &self,
        device_id: PCWSTR,
        default: i32,
        default_period: *mut i64,
        min_period: *mut i64,
    ) -> HRESULT;
    fn set_processing_period(&self, device_id: PCWSTR, period: *mut i64) -> HRESULT;
    fn get_share_mode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn set_share_mode(&self, device_id: PCWSTR, mode: *mut c_void) -> HRESULT;
    fn get_property_value(
        &self,
        device_id: PCWSTR,
        b_fx_store: i32,
        key: *const c_void,
        pv: *mut c_void,
    ) -> HRESULT;
    fn set_property_value(
        &self,
        device_id: PCWSTR,
        b_fx_store: i32,
        key: *const c_void,
        pv: *mut c_void,
    ) -> HRESULT;
    fn set_default_endpoint(&self, device_id: PCWSTR, role: ERole) -> HRESULT;
    fn set_endpoint_visibility(&self, device_id: PCWSTR, visible: i32) -> HRESULT;
}

/// Global backup of the original default playback device so panic hooks and Ctrl+C handlers
/// can always restore the user's speakers even if the async runtime is aborted.
fn global_restore_slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// Sets the Windows system default audio endpoint for Console, Multimedia, and Communications roles.
pub fn set_default_playback_device(device_id: &str) -> Result<()> {
    let _com = ComGuard::init_multithreaded()?;
    let policy: IPolicyConfig = unsafe {
        CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
            .context("Failed to instantiate IPolicyConfig COM client")?
    };

    let wide = HSTRING::from(device_id);
    for role in [eConsole, eMultimedia, eCommunications] {
        let hr = unsafe { policy.set_default_endpoint(PCWSTR(wide.as_ptr()), role) };
        if hr.is_err() {
            return Err(windows::core::Error::from(hr))
                .with_context(|| format!("SetDefaultEndpoint failed for role {:?}", role));
        }
    }
    Ok(())
}

fn restore_marker_path() -> PathBuf {
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local_app_data)
            .join("lan-audio-cast")
            .join("restore_endpoint.txt")
    } else {
        std::env::temp_dir().join("lan-audio-cast-restore-endpoint.txt")
    }
}

pub(crate) fn persist_restore_marker(
    path: &Path,
    previous_device_id: &str,
    virtual_sink_id: &str,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create {}", parent.display()))?;
    }
    let payload = format!("{}\n{}", previous_device_id.trim(), virtual_sink_id.trim());
    std::fs::write(path, payload)
        .with_context(|| format!("Failed to write {}", path.display()))?;
    Ok(())
}

pub(crate) fn read_restore_marker(path: &Path) -> Option<(String, Option<String>)> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let prev_id = lines.next()?.to_string();
    let sink_id = lines.next().map(ToOwned::to_owned);
    Some((prev_id, sink_id))
}

pub(crate) fn clear_restore_marker(path: &Path) {
    let _ = std::fs::remove_file(path);
}

fn find_fallback_physical_render_device(exclude_id: &str) -> Option<String> {
    let devices = list_audio_devices().ok()?;
    devices
        .into_iter()
        .find(|d| d.kind == DeviceKind::Render && d.id != exclude_id && !d.is_virtual_sink)
        .map(|d| d.id)
}

fn restore_device_or_physical_fallback(target_id: &str, virtual_sink_id: &str) {
    if let Err(err) = set_default_playback_device(target_id) {
        warn!("Could not restore previous playback device {target_id} ({err:#}); trying physical fallback...");
        if let Some(fallback_id) = find_fallback_physical_render_device(virtual_sink_id) {
            if let Err(err2) = set_default_playback_device(&fallback_id) {
                warn!("Physical fallback restore also failed: {err2:#}");
            } else {
                info!("Restored Windows default playback to active physical device: {fallback_id}");
            }
        }
    }
}

/// Recovers Windows default speakers on startup if a previous Silent Mode session crashed or was force-killed.
pub fn recover_stale_virtual_sink_on_startup() {
    let marker = restore_marker_path();
    let Some((saved_id, saved_sink_id)) = read_restore_marker(&marker) else {
        return;
    };

    let devices = list_audio_devices().unwrap_or_default();
    let current_default = get_default_render_device_id().ok().flatten();
    let stuck_on_virtual = current_default
        .as_deref()
        .map(|cur| {
            saved_sink_id.as_deref() == Some(cur)
                || devices.iter().any(|d| d.id == cur && d.is_virtual_sink)
        })
        .unwrap_or(false);

    if stuck_on_virtual {
        let exclude = saved_sink_id.as_deref().unwrap_or("");
        let target = if devices
            .iter()
            .any(|d| d.kind == DeviceKind::Render && d.id == saved_id && !d.is_virtual_sink)
        {
            Some(saved_id)
        } else {
            find_fallback_physical_render_device(exclude)
        };

        if let Some(restore_id) = target {
            info!(
                "Recovering Windows default playback device after unclean exit: {}",
                restore_id
            );
            if let Err(err) = set_default_playback_device(&restore_id) {
                warn!("Startup default audio endpoint recovery failed: {err:#}");
                return;
            }
        }
    }

    clear_restore_marker(&marker);
}

/// Emergency restore callable from Ctrl+C or panic hooks.
pub fn emergency_restore_default_device() {
    let marker = restore_marker_path();
    let from_slot = global_restore_slot()
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    let marker_pair = read_restore_marker(&marker);
    let sink_exclude = marker_pair
        .as_ref()
        .and_then(|(_, s)| s.as_deref())
        .unwrap_or("");
    let target = from_slot.or_else(|| marker_pair.as_ref().map(|(p, _)| p.clone()));
    if let Some(prev_id) = target {
        info!("Emergency restoring Windows default playback device: {prev_id}");
        restore_device_or_physical_fallback(&prev_id, sink_exclude);
        clear_restore_marker(&marker);
    }
}

/// RAII guard that switches Windows' default playback device to a virtual sink
/// and guarantees restoring the original speakers when dropped or explicitly restored.
pub struct DefaultEndpointGuard {
    previous_device_id: Option<String>,
    virtual_sink_id: String,
}

impl DefaultEndpointGuard {
    pub fn switch_to(virtual_sink_id: &str) -> Result<Self> {
        let marker = restore_marker_path();
        let current = get_default_render_device_id()?;
        let devices = list_audio_devices().unwrap_or_default();

        let current_is_physical = current
            .as_deref()
            .map(|id| {
                id != virtual_sink_id
                    && !devices.iter().any(|d| d.id == id && d.is_virtual_sink)
            })
            .unwrap_or(false);

        let restore_target = if current_is_physical {
            current.clone()
        } else {
            read_restore_marker(&marker)
                .map(|(saved, _)| saved)
                .filter(|saved| {
                    saved != virtual_sink_id
                        && devices
                            .iter()
                            .any(|d| d.kind == DeviceKind::Render && d.id == *saved && !d.is_virtual_sink)
                })
                .or_else(|| find_fallback_physical_render_device(virtual_sink_id))
        };

        if let Some(ref prev_id) = restore_target {
            if let Ok(mut slot) = global_restore_slot().lock() {
                *slot = Some(prev_id.clone());
            }
            if let Err(err) = persist_restore_marker(&marker, prev_id, virtual_sink_id) {
                warn!("Could not persist endpoint restore marker: {err:#}");
            }
        }

        if current.as_deref() != Some(virtual_sink_id) {
            if let Err(err) = set_default_playback_device(virtual_sink_id) {
                if let Ok(mut slot) = global_restore_slot().lock() {
                    *slot = None;
                }
                if current_is_physical {
                    clear_restore_marker(&marker);
                }
                return Err(err);
            }
            info!(
                "Switched Windows default playback device from {:?} to {}",
                restore_target, virtual_sink_id
            );
        } else {
            info!(
                "Windows default playback already on virtual sink {}; armed physical restore target {:?}",
                virtual_sink_id, restore_target
            );
        }

        Ok(Self {
            previous_device_id: restore_target,
            virtual_sink_id: virtual_sink_id.to_string(),
        })
    }

    pub fn previous_device_id(&self) -> Option<&str> {
        self.previous_device_id.as_deref()
    }

    pub fn restore(mut self) {
        self.restore_inner();
    }

    fn restore_inner(&mut self) {
        if let Some(prev_id) = self.previous_device_id.take() {
            if let Ok(mut slot) = global_restore_slot().lock() {
                if slot.as_deref() == Some(prev_id.as_str()) {
                    *slot = None;
                }
            }
            info!("Restoring Windows default playback device: {prev_id}");
            restore_device_or_physical_fallback(&prev_id, &self.virtual_sink_id);
            clear_restore_marker(&restore_marker_path());
        }
    }
}

impl Drop for DefaultEndpointGuard {
    fn drop(&mut self) {
        self.restore_inner();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_marker_persists_reads_and_clears_cleanly() {
        let dir = std::env::temp_dir().join(format!("lac-policy-test-{}", uuid::Uuid::new_v4()));
        let marker = dir.join("restore_endpoint.txt");

        assert!(read_restore_marker(&marker).is_none());
        persist_restore_marker(&marker, "{phys-speaker-id}", "{virtual-sink-id}")
            .expect("persist marker");

        let parsed = read_restore_marker(&marker).expect("read marker");
        assert_eq!(parsed.0, "{phys-speaker-id}");
        assert_eq!(parsed.1.as_deref(), Some("{virtual-sink-id}"));

        clear_restore_marker(&marker);
        assert!(read_restore_marker(&marker).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
