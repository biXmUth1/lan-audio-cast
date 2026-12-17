use anyhow::{Context, Result};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use tracing::{info, warn};
use windows::Win32::Media::Audio::{eCommunications, eConsole, eMultimedia, ERole};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows_core::{interface, GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, PCWSTR};

use super::devices::{get_default_render_device_id, ComGuard};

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

/// Emergency restore callable from Ctrl+C or panic hooks.
pub fn emergency_restore_default_device() {
    if let Ok(mut slot) = global_restore_slot().lock() {
        if let Some(prev_id) = slot.take() {
            info!("Emergency restoring Windows default playback device: {prev_id}");
            if let Err(err) = set_default_playback_device(&prev_id) {
                warn!("Emergency audio restore failed: {err:#}");
            }
        }
    }
}

/// RAII guard that switches Windows' default playback device to a virtual sink
/// and guarantees restoring the original speakers when dropped or explicitly restored.
pub struct DefaultEndpointGuard {
    previous_device_id: Option<String>,
}

impl DefaultEndpointGuard {
    pub fn switch_to(virtual_sink_id: &str) -> Result<Self> {
        let previous = get_default_render_device_id()?;
        if previous.as_deref() == Some(virtual_sink_id) {
            info!("Windows default playback device is already set to virtual sink");
            return Ok(Self {
                previous_device_id: None,
            });
        }

        if let Some(ref prev_id) = previous {
            if let Ok(mut slot) = global_restore_slot().lock() {
                *slot = Some(prev_id.clone());
            }
        }

        if let Err(err) = set_default_playback_device(virtual_sink_id) {
            // Clear emergency slot if switch failed
            if let Ok(mut slot) = global_restore_slot().lock() {
                *slot = None;
            }
            return Err(err);
        }

        info!(
            "Switched Windows default playback device from {:?} to {}",
            previous, virtual_sink_id
        );

        Ok(Self {
            previous_device_id: previous,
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
            if let Err(err) = set_default_playback_device(&prev_id) {
                warn!("Failed to restore Windows default playback device: {err:#}");
            }
        }
    }
}

impl Drop for DefaultEndpointGuard {
    fn drop(&mut self) {
        self.restore_inner();
    }
}
