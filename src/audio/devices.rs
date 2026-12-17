use anyhow::{Context, Result};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED, STGM_READ,
};

use super::{is_likely_virtual_sink, AudioDeviceInfo, DeviceKind};

/// RAII COM initializer for worker threads.
pub struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub fn init_multithreaded() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in another apartment; still usable.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(windows::core::Error::from(hr)).context("CoInitializeEx failed")
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

pub fn get_device_id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let pwstr = device.GetId().context("IMMDevice::GetId failed")?;
        let s = pwstr.to_string().context("Invalid UTF-16 device ID")?;
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Ok(s)
    }
}

pub fn get_device_name(device: &IMMDevice) -> Result<String> {
    unsafe {
        let store = device
            .OpenPropertyStore(STGM_READ)
            .context("IMMDevice::OpenPropertyStore failed")?;
        let prop = store
            .GetValue(&PKEY_Device_FriendlyName)
            .context("IPropertyStore::GetValue(FriendlyName) failed")?;
        let name = prop.to_string();
        Ok(if name.is_empty() {
            "Unknown Audio Device".to_string()
        } else {
            name
        })
    }
}

pub fn create_enumerator() -> Result<IMMDeviceEnumerator> {
    unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("CoCreateInstance(MMDeviceEnumerator) failed")
    }
}

pub fn get_default_render_device_id() -> Result<Option<String>> {
    let _com = ComGuard::init_multithreaded()?;
    let enumerator = create_enumerator()?;
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) };
    match device {
        Ok(dev) => Ok(Some(get_device_id(&dev)?)),
        Err(_) => Ok(None),
    }
}

pub fn list_audio_devices() -> Result<Vec<AudioDeviceInfo>> {
    let _com = ComGuard::init_multithreaded()?;
    let enumerator = create_enumerator()?;

    let default_render_id = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .ok()
        .and_then(|d| get_device_id(&d).ok());

    let default_capture_id = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        .ok()
        .and_then(|d| get_device_id(&d).ok());

    let mut result = Vec::new();
    enumerate_flow(
        &enumerator,
        eRender,
        DeviceKind::Render,
        default_render_id.as_deref(),
        &mut result,
    )?;
    enumerate_flow(
        &enumerator,
        eCapture,
        DeviceKind::Capture,
        default_capture_id.as_deref(),
        &mut result,
    )?;

    Ok(result)
}

fn enumerate_flow(
    enumerator: &IMMDeviceEnumerator,
    flow: EDataFlow,
    kind: DeviceKind,
    default_id: Option<&str>,
    out: &mut Vec<AudioDeviceInfo>,
) -> Result<()> {
    unsafe {
        let collection = enumerator
            .EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)
            .context("EnumAudioEndpoints failed")?;
        let count = collection.GetCount().context("GetCount failed")?;
        for idx in 0..count {
            if let Ok(dev) = collection.Item(idx) {
                if let Ok(id) = get_device_id(&dev) {
                    let name = get_device_name(&dev).unwrap_or_else(|_| id.clone());
                    let is_default = default_id == Some(id.as_str());
                    let is_virtual_sink =
                        kind == DeviceKind::Render && is_likely_virtual_sink(&name);
                    out.push(AudioDeviceInfo {
                        id,
                        name,
                        kind,
                        is_default,
                        is_virtual_sink,
                    });
                }
            }
        }
    }
    Ok(())
}
