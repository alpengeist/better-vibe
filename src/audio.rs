//! Native Windows Core Audio configuration manager for the Ulanzi AU05 Vibe Key.
//!
//! Ensures the Vibe Key microphone is set as the Windows default input across all
//! roles (`Console`, `Multimedia`, `Communications`), unmutes it (lifting 0% gain to
//! 80% unless a custom minimum is configured), and redirects Windows Render roles
//! away from the speakerless Vibe Key Hands-Free playback endpoint.

use std::ffi::{c_void, OsString};
use std::mem::zeroed;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ,
};
use windows_sys::Win32::System::Variant::VT_LPWSTR;

use crate::config::AudioConfig;

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

const E_RENDER: i32 = 0;
const E_CAPTURE: i32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 1;
const STGM_READ: u32 = 0;

const GUID_ZERO: GUID = GUID {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0; 8],
};

/// `CLSID_MMDeviceEnumerator` `{BCDE0395-E52F-467C-8E3D-C4579291692E}`
const CLSID_MMDEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xBCDE_0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

/// `IID_IMMDeviceEnumerator` `{A95664D2-9614-4F35-A746-DE8DB63617E6}`
const IID_IMMDEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xA956_64D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};

/// `IID_IAudioEndpointVolume` `{5CDF2C82-841E-4546-9722-0CF74078229A}`
const IID_IAUDIO_ENDPOINT_VOLUME: GUID = GUID {
    data1: 0x5CDF_2C82,
    data2: 0x841E,
    data3: 0x4546,
    data4: [0x97, 0x22, 0x0C, 0xF7, 0x40, 0x78, 0x22, 0x9A],
};

/// `CLSID_PolicyConfigClient` `{870AF99C-171D-4F9E-AF0D-E63DF40C2BC9}`
const CLSID_POLICY_CONFIG: GUID = GUID {
    data1: 0x870A_F99C,
    data2: 0x171D,
    data3: 0x4F9E,
    data4: [0xAF, 0x0D, 0xE6, 0x3D, 0xF4, 0x0C, 0x2B, 0xC9],
};

/// `IID_IPolicyConfig` `{F8679F50-850A-41CF-9C72-430F290290C8}`
const IID_IPOLICY_CONFIG: GUID = GUID {
    data1: 0xF867_9F50,
    data2: 0x850A,
    data3: 0x41CF,
    data4: [0x9C, 0x72, 0x43, 0x0F, 0x29, 0x02, 0x90, 0xC8],
};

/// `PKEY_Device_FriendlyName` (`{a45c254e-df1c-4efd-8020-67d146a850e0}`, pid = 14)
const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: GUID {
        data1: 0xA45C_254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 14,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyKey {
    fmtid: GUID,
    pid: u32,
}

#[repr(C)]
struct IUnknownVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    unknown: IUnknownVtbl,
    enum_audio_endpoints: unsafe extern "system" fn(
        this: *mut c_void,
        data_flow: i32,
        state_mask: u32,
        pp_devices: *mut *mut c_void,
    ) -> i32,
    get_default_audio_endpoint: unsafe extern "system" fn(
        this: *mut c_void,
        data_flow: i32,
        role: i32,
        pp_endpoint: *mut *mut c_void,
    ) -> i32,
    get_device: unsafe extern "system" fn(
        this: *mut c_void,
        pwstr_id: *const u16,
        pp_device: *mut *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct IMMDeviceCollectionVtbl {
    unknown: IUnknownVtbl,
    get_count: unsafe extern "system" fn(this: *mut c_void, pc_devices: *mut u32) -> i32,
    item: unsafe extern "system" fn(
        this: *mut c_void,
        n_device: u32,
        pp_device: *mut *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct IMMDeviceVtbl {
    unknown: IUnknownVtbl,
    activate: unsafe extern "system" fn(
        this: *mut c_void,
        iid: *const GUID,
        dw_cls_ctx: u32,
        p_activation_params: *mut c_void,
        pp_interface: *mut *mut c_void,
    ) -> i32,
    open_property_store: unsafe extern "system" fn(
        this: *mut c_void,
        stgm_access: u32,
        pp_properties: *mut *mut c_void,
    ) -> i32,
    get_id: unsafe extern "system" fn(this: *mut c_void, ppstr_id: *mut *mut u16) -> i32,
    get_state: unsafe extern "system" fn(this: *mut c_void, pdw_state: *mut u32) -> i32,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    unknown: IUnknownVtbl,
    get_count: usize,
    get_at: usize,
    get_value: unsafe extern "system" fn(
        this: *mut c_void,
        key: *const PropertyKey,
        pv: *mut PROPVARIANT,
    ) -> i32,
}

#[repr(C)]
struct IAudioEndpointVolumeVtbl {
    unknown: IUnknownVtbl,
    register_control_change_notify: usize,
    unregister_control_change_notify: usize,
    get_channel_count: usize,
    set_master_volume_level: usize,
    set_master_volume_level_scalar: unsafe extern "system" fn(
        this: *mut c_void,
        level: f32,
        event_ctx: *const GUID,
    ) -> i32,
    get_master_volume_level: usize,
    get_master_volume_level_scalar:
        unsafe extern "system" fn(this: *mut c_void, level: *mut f32) -> i32,
    set_channel_volume_level: usize,
    set_channel_volume_level_scalar: usize,
    get_channel_volume_level: usize,
    get_channel_volume_level_scalar: usize,
    set_mute:
        unsafe extern "system" fn(this: *mut c_void, mute: i32, event_ctx: *const GUID) -> i32,
    get_mute: unsafe extern "system" fn(this: *mut c_void, mute: *mut i32) -> i32,
}

#[repr(C)]
struct IPolicyConfigVtbl {
    unknown: IUnknownVtbl,
    get_mix_format: usize,
    get_device_format: usize,
    reset_device_format: usize,
    set_device_format: usize,
    get_processing_period: usize,
    set_processing_period: usize,
    get_share_mode: usize,
    set_share_mode: usize,
    get_property_value: usize,
    set_property_value: usize,
    set_default_endpoint:
        unsafe extern "system" fn(this: *mut c_void, device_id: *const u16, role: i32) -> i32,
    set_endpoint_visibility: usize,
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self> {
        let hr = unsafe { CoInitializeEx(null(), COINIT_MULTITHREADED as u32) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            bail!("CoInitializeEx failed with HRESULT 0x{:08X}", hr as u32);
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct ComPtr {
    raw: *mut c_void,
}

impl ComPtr {
    unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        if raw.is_null() {
            None
        } else {
            Some(Self { raw })
        }
    }

    unsafe fn vtbl<V>(&self) -> &V {
        let vtbl_ptr = *(self.raw as *const *const V);
        &*vtbl_ptr
    }
}

impl Drop for ComPtr {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe {
                let vtbl = *(self.raw as *const *const IUnknownVtbl);
                ((*vtbl).release)(self.raw);
            }
            self.raw = null_mut();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioRole {
    Console = 0,
    Multimedia = 1,
    Communications = 2,
}

impl AudioRole {
    pub const ALL: [AudioRole; 3] = [
        AudioRole::Console,
        AudioRole::Multimedia,
        AudioRole::Communications,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AudioRole::Console => "Console",
            AudioRole::Multimedia => "Multimedia",
            AudioRole::Communications => "Communications",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEndpointInfo {
    pub id: String,
    pub name: String,
    pub volume_percent: Option<u8>,
    pub muted: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioDefaults {
    pub console: Option<AudioEndpointInfo>,
    pub multimedia: Option<AudioEndpointInfo>,
    pub communications: Option<AudioEndpointInfo>,
}

impl AudioDefaults {
    pub fn for_role(&self, role: AudioRole) -> Option<&AudioEndpointInfo> {
        match role {
            AudioRole::Console => self.console.as_ref(),
            AudioRole::Multimedia => self.multimedia.as_ref(),
            AudioRole::Communications => self.communications.as_ref(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MicPrivacyStatus {
    pub global: Option<String>,
    pub desktop_apps: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSnapshot {
    pub render_defaults: AudioDefaults,
    pub capture_defaults: AudioDefaults,
    pub active_render: Vec<AudioEndpointInfo>,
    pub active_capture: Vec<AudioEndpointInfo>,
    pub privacy: MicPrivacyStatus,
}

#[derive(Debug, Clone, Default)]
pub struct AudioApplyReport {
    pub matched_mic: Option<AudioEndpointInfo>,
    pub changes: Vec<String>,
    pub warnings: Vec<String>,
}

/// Case-insensitive substring match against configured endpoint patterns.
pub fn matches_any_pattern(name: &str, patterns: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    patterns.iter().any(|p| {
        let needle = p.trim().to_ascii_lowercase();
        !needle.is_empty() && lower.contains(&needle)
    })
}

/// Selects the best active Vibe Key microphone endpoint.
/// Prefers non-Hands-Free (e.g., USB `Microphone (AU05)`) over Bluetooth Hands-Free when both exist.
pub fn select_mic_endpoint<'a>(
    endpoints: &'a [AudioEndpointInfo],
    patterns: &[String],
) -> Option<&'a AudioEndpointInfo> {
    let matching: Vec<&AudioEndpointInfo> = endpoints
        .iter()
        .filter(|ep| matches_any_pattern(&ep.name, patterns))
        .collect();
    if matching.is_empty() {
        return None;
    }
    matching
        .iter()
        .copied()
        .find(|ep| !ep.name.to_ascii_lowercase().contains("hands-free"))
        .or_else(|| matching.first().copied())
}

/// Selects a fallback playback endpoint that does not match `avoid_patterns`.
/// Prefers current Render `Console`, then `Multimedia`, then the first active non-avoided device.
pub fn select_fallback_render_endpoint<'a>(
    defaults: &'a AudioDefaults,
    active: &'a [AudioEndpointInfo],
    avoid_patterns: &[String],
) -> Option<&'a AudioEndpointInfo> {
    if let Some(ep) = defaults.console.as_ref() {
        if !matches_any_pattern(&ep.name, avoid_patterns) {
            return Some(ep);
        }
    }
    if let Some(ep) = defaults.multimedia.as_ref() {
        if !matches_any_pattern(&ep.name, avoid_patterns) {
            return Some(ep);
        }
    }
    active
        .iter()
        .find(|ep| !matches_any_pattern(&ep.name, avoid_patterns))
}

/// Computes whether capture volume needs adjustment.
/// If `min_pct` is specified (clamped to `0..=100`), lifts volumes below it.
/// Otherwise preserves user gain unless volume is 0%, in which case it lifts to 80%.
pub fn compute_target_volume(current_pct: u8, min_pct: Option<u8>) -> Option<u8> {
    match min_pct {
        Some(min) => {
            let target = min.min(100);
            if current_pct < target {
                Some(target)
            } else {
                None
            }
        }
        None => {
            if current_pct == 0 {
                Some(80)
            } else {
                None
            }
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsString::from(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    OsString::from_wide(slice).to_string_lossy().into_owned()
}

fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w = to_wide_null(subkey);
    let value_w = to_wide_null(value_name);
    let mut size: u32 = 0;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            null_mut(),
            &mut size,
        )
    };
    if rc != 0 || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize + 1) / 2];
    let rc2 = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            value_w.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if rc2 != 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(OsString::from_wide(&buf[..end]).to_string_lossy().into_owned())
}

fn read_mic_privacy_status() -> MicPrivacyStatus {
    MicPrivacyStatus {
        global: read_hkcu_string(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone",
            "Value",
        ),
        desktop_apps: read_hkcu_string(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged",
            "Value",
        ),
    }
}

fn create_device_enumerator() -> Result<ComPtr> {
    let mut raw = null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut raw,
        )
    };
    if hr != S_OK || raw.is_null() {
        bail!(
            "CoCreateInstance(MMDeviceEnumerator) failed with HRESULT 0x{:08X}",
            hr as u32
        );
    }
    Ok(unsafe { ComPtr::from_raw(raw).unwrap() })
}

fn create_policy_config() -> Result<ComPtr> {
    let mut raw = null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_POLICY_CONFIG,
            null_mut(),
            CLSCTX_ALL,
            &IID_IPOLICY_CONFIG,
            &mut raw,
        )
    };
    if hr != S_OK || raw.is_null() {
        bail!(
            "CoCreateInstance(PolicyConfigClient) failed with HRESULT 0x{:08X}",
            hr as u32
        );
    }
    Ok(unsafe { ComPtr::from_raw(raw).unwrap() })
}

fn set_default_endpoint(policy: &ComPtr, device_id: &str, role: AudioRole) -> Result<()> {
    let id_w = to_wide_null(device_id);
    let hr = unsafe {
        let vtbl = policy.vtbl::<IPolicyConfigVtbl>();
        (vtbl.set_default_endpoint)(policy.raw, id_w.as_ptr(), role as i32)
    };
    if hr != S_OK {
        bail!(
            "IPolicyConfig::SetDefaultEndpoint({device_id}, {}) failed with HRESULT 0x{:08X}",
            role.label(),
            hr as u32
        );
    }
    Ok(())
}

fn read_device_info(device: &ComPtr) -> Result<AudioEndpointInfo> {
    let mut id_ptr: *mut u16 = null_mut();
    let hr_id = unsafe {
        let vtbl = device.vtbl::<IMMDeviceVtbl>();
        (vtbl.get_id)(device.raw, &mut id_ptr)
    };
    if hr_id != S_OK || id_ptr.is_null() {
        bail!("IMMDevice::GetId failed with HRESULT 0x{:08X}", hr_id as u32);
    }
    let id = unsafe {
        let s = wide_ptr_to_string(id_ptr);
        CoTaskMemFree(id_ptr as *const c_void);
        s
    };

    let name = read_friendly_name(device).unwrap_or_else(|| "(unknown)".to_string());
    let (volume_percent, muted) = read_volume_and_mute(device);

    Ok(AudioEndpointInfo {
        id,
        name,
        volume_percent,
        muted,
    })
}

fn read_friendly_name(device: &ComPtr) -> Option<String> {
    let mut store_raw = null_mut();
    let hr = unsafe {
        let vtbl = device.vtbl::<IMMDeviceVtbl>();
        (vtbl.open_property_store)(device.raw, STGM_READ, &mut store_raw)
    };
    if hr != S_OK || store_raw.is_null() {
        return None;
    }
    let store = unsafe { ComPtr::from_raw(store_raw)? };

    let mut pv: PROPVARIANT = unsafe { zeroed() };
    let hr_val = unsafe {
        let vtbl = store.vtbl::<IPropertyStoreVtbl>();
        (vtbl.get_value)(store.raw, &PKEY_DEVICE_FRIENDLY_NAME, &mut pv)
    };
    let result = if hr_val == S_OK {
        unsafe {
            let inner = &pv.Anonymous.Anonymous;
            if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
                Some(wide_ptr_to_string(inner.Anonymous.pwszVal))
            } else {
                None
            }
        }
    } else {
        None
    };
    unsafe {
        let _ = PropVariantClear(&mut pv);
    }
    result
}

fn activate_endpoint_volume(device: &ComPtr) -> Option<ComPtr> {
    let mut vol_raw = null_mut();
    let hr = unsafe {
        let vtbl = device.vtbl::<IMMDeviceVtbl>();
        (vtbl.activate)(
            device.raw,
            &IID_IAUDIO_ENDPOINT_VOLUME,
            CLSCTX_ALL,
            null_mut(),
            &mut vol_raw,
        )
    };
    if hr == S_OK {
        unsafe { ComPtr::from_raw(vol_raw) }
    } else {
        None
    }
}

fn read_volume_and_mute(device: &ComPtr) -> (Option<u8>, Option<bool>) {
    let Some(vol) = activate_endpoint_volume(device) else {
        return (None, None);
    };
    let mut scalar: f32 = 0.0;
    let hr_v = unsafe {
        let vtbl = vol.vtbl::<IAudioEndpointVolumeVtbl>();
        (vtbl.get_master_volume_level_scalar)(vol.raw, &mut scalar)
    };
    let vol_pct = if hr_v == S_OK {
        Some((scalar.clamp(0.0, 1.0) * 100.0).round() as u8)
    } else {
        None
    };

    let mut mute_raw: i32 = 0;
    let hr_m = unsafe {
        let vtbl = vol.vtbl::<IAudioEndpointVolumeVtbl>();
        (vtbl.get_mute)(vol.raw, &mut mute_raw)
    };
    let muted = if hr_m == S_OK {
        Some(mute_raw != 0)
    } else {
        None
    };
    (vol_pct, muted)
}

fn get_device_by_id(enumerator: &ComPtr, device_id: &str) -> Result<ComPtr> {
    let id_w = to_wide_null(device_id);
    let mut dev_raw = null_mut();
    let hr = unsafe {
        let vtbl = enumerator.vtbl::<IMMDeviceEnumeratorVtbl>();
        (vtbl.get_device)(enumerator.raw, id_w.as_ptr(), &mut dev_raw)
    };
    if hr != S_OK || dev_raw.is_null() {
        bail!(
            "IMMDeviceEnumerator::GetDevice({device_id}) failed with HRESULT 0x{:08X}",
            hr as u32
        );
    }
    Ok(unsafe { ComPtr::from_raw(dev_raw).unwrap() })
}

fn enumerate_active_endpoints(enumerator: &ComPtr, data_flow: i32) -> Result<Vec<AudioEndpointInfo>> {
    let mut col_raw = null_mut();
    let hr = unsafe {
        let vtbl = enumerator.vtbl::<IMMDeviceEnumeratorVtbl>();
        (vtbl.enum_audio_endpoints)(enumerator.raw, data_flow, DEVICE_STATE_ACTIVE, &mut col_raw)
    };
    if hr != S_OK || col_raw.is_null() {
        bail!(
            "EnumAudioEndpoints(flow={data_flow}) failed with HRESULT 0x{:08X}",
            hr as u32
        );
    }
    let col = unsafe { ComPtr::from_raw(col_raw).unwrap() };

    let mut count: u32 = 0;
    let hr_cnt = unsafe {
        let vtbl = col.vtbl::<IMMDeviceCollectionVtbl>();
        (vtbl.get_count)(col.raw, &mut count)
    };
    if hr_cnt != S_OK {
        bail!(
            "IMMDeviceCollection::GetCount failed with HRESULT 0x{:08X}",
            hr_cnt as u32
        );
    }

    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut dev_raw = null_mut();
        let hr_item = unsafe {
            let vtbl = col.vtbl::<IMMDeviceCollectionVtbl>();
            (vtbl.item)(col.raw, i, &mut dev_raw)
        };
        if hr_item != S_OK || dev_raw.is_null() {
            continue;
        }
        let dev = unsafe { ComPtr::from_raw(dev_raw).unwrap() };
        if let Ok(info) = read_device_info(&dev) {
            out.push(info);
        }
    }
    Ok(out)
}

fn read_defaults(enumerator: &ComPtr, data_flow: i32) -> AudioDefaults {
    let get_role = |role: AudioRole| -> Option<AudioEndpointInfo> {
        let mut dev_raw = null_mut();
        let hr = unsafe {
            let vtbl = enumerator.vtbl::<IMMDeviceEnumeratorVtbl>();
            (vtbl.get_default_audio_endpoint)(enumerator.raw, data_flow, role as i32, &mut dev_raw)
        };
        if hr != S_OK || dev_raw.is_null() {
            return None;
        }
        let dev = unsafe { ComPtr::from_raw(dev_raw)? };
        read_device_info(&dev).ok()
    };

    AudioDefaults {
        console: get_role(AudioRole::Console),
        multimedia: get_role(AudioRole::Multimedia),
        communications: get_role(AudioRole::Communications),
    }
}

fn snapshot_with_enumerator(enumerator: &ComPtr) -> Result<AudioSnapshot> {
    Ok(AudioSnapshot {
        render_defaults: read_defaults(enumerator, E_RENDER),
        capture_defaults: read_defaults(enumerator, E_CAPTURE),
        active_render: enumerate_active_endpoints(enumerator, E_RENDER)?,
        active_capture: enumerate_active_endpoints(enumerator, E_CAPTURE)?,
        privacy: read_mic_privacy_status(),
    })
}

/// Queries active Windows Render/Capture endpoints, role defaults, volume/mute, and mic privacy.
pub fn inspect_audio_state() -> Result<AudioSnapshot> {
    let _com = ComGuard::init()?;
    let enumerator = create_device_enumerator()?;
    snapshot_with_enumerator(&enumerator)
}

/// Checks Windows audio configuration against `[audio]` and repairs defaults/mute/volume.
pub fn ensure_windows_audio_config(cfg: &AudioConfig) -> Result<AudioApplyReport> {
    let _com = ComGuard::init()?;
    let enumerator = create_device_enumerator()?;
    let snap = snapshot_with_enumerator(&enumerator)?;
    let mut report = AudioApplyReport::default();

    if snap
        .privacy
        .global
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("deny"))
    {
        report.warnings.push(
            "Windows microphone privacy permission is set to Deny (Settings > Privacy & security > Microphone)".to_string(),
        );
    }
    if snap
        .privacy
        .desktop_apps
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("deny"))
    {
        report.warnings.push(
            "Windows microphone access for desktop apps (NonPackaged) is set to Deny".to_string(),
        );
    }

    let mut policy: Option<ComPtr> = None;

    if cfg.ensure_mic_default {
        if let Some(mic) = select_mic_endpoint(&snap.active_capture, &cfg.mic_match) {
            report.matched_mic = Some(mic.clone());
            for role in AudioRole::ALL {
                let current_id = snap.capture_defaults.for_role(role).map(|d| d.id.as_str());
                if current_id != Some(mic.id.as_str()) {
                    let pc = match &policy {
                        Some(p) => p,
                        None => policy.insert(create_policy_config()?),
                    };
                    set_default_endpoint(pc, &mic.id, role)?;
                    let prev_name = snap
                        .capture_defaults
                        .for_role(role)
                        .map(|d| d.name.as_str())
                        .unwrap_or("(none)");
                    report.changes.push(format!(
                        "Capture {} default: '{}' -> '{}'",
                        role.label(),
                        prev_name,
                        mic.name
                    ));
                }
            }

            if cfg.unmute_mic {
                if let Ok(dev) = get_device_by_id(&enumerator, &mic.id) {
                    if let Some(vol) = activate_endpoint_volume(&dev) {
                        if mic.muted == Some(true) {
                            let hr = unsafe {
                                let vtbl = vol.vtbl::<IAudioEndpointVolumeVtbl>();
                                (vtbl.set_mute)(vol.raw, 0, &GUID_ZERO)
                            };
                            if hr == S_OK {
                                report
                                    .changes
                                    .push(format!("Unmuted microphone '{}'", mic.name));
                            } else {
                                report.warnings.push(format!(
                                    "Failed to unmute '{}' (HRESULT 0x{:08X})",
                                    mic.name, hr as u32
                                ));
                            }
                        }

                        if let Some(current_pct) = mic.volume_percent {
                            if let Some(target_pct) =
                                compute_target_volume(current_pct, cfg.min_mic_volume_percent)
                            {
                                let scalar = (target_pct as f32) / 100.0;
                                let hr = unsafe {
                                    let vtbl = vol.vtbl::<IAudioEndpointVolumeVtbl>();
                                    (vtbl.set_master_volume_level_scalar)(
                                        vol.raw,
                                        scalar,
                                        &GUID_ZERO,
                                    )
                                };
                                if hr == S_OK {
                                    report.changes.push(format!(
                                        "Adjusted microphone '{}' volume: {}% -> {}%",
                                        mic.name, current_pct, target_pct
                                    ));
                                } else {
                                    report.warnings.push(format!(
                                        "Failed to set volume on '{}' (HRESULT 0x{:08X})",
                                        mic.name, hr as u32
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let available = if snap.active_capture.is_empty() {
                "(none)".to_string()
            } else {
                snap.active_capture
                    .iter()
                    .map(|e| e.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            report.warnings.push(format!(
                "No active Vibe Key microphone matched {:?} (active capture devices: {available})",
                cfg.mic_match
            ));
        }
    }

    if cfg.avoid_vibekey_output {
        let hijacked_roles: Vec<AudioRole> = AudioRole::ALL
            .into_iter()
            .filter(|role| {
                snap.render_defaults
                    .for_role(*role)
                    .is_some_and(|ep| matches_any_pattern(&ep.name, &cfg.mic_match))
            })
            .collect();

        if !hijacked_roles.is_empty() {
            if let Some(fallback) = select_fallback_render_endpoint(
                &snap.render_defaults,
                &snap.active_render,
                &cfg.mic_match,
            ) {
                for role in hijacked_roles {
                    let pc = match &policy {
                        Some(p) => p,
                        None => policy.insert(create_policy_config()?),
                    };
                    set_default_endpoint(pc, &fallback.id, role)?;
                    let prev_name = snap
                        .render_defaults
                        .for_role(role)
                        .map(|d| d.name.as_str())
                        .unwrap_or("(none)");
                    report.changes.push(format!(
                        "Render {} default: '{}' -> '{}'",
                        role.label(),
                        prev_name,
                        fallback.name
                    ));
                }
            } else {
                report.warnings.push(
                    "Vibe Key output endpoint is assigned to a Render role, but no non-Vibe-Key playback device is active".to_string(),
                );
            }
        }
    }

    Ok(report)
}

/// Applies `[audio]` configuration, retrying up to `max_wait_ms` if the Vibe Key mic
/// hasn't finished enumerating yet (e.g., right after Bluetooth ACL/SPP reconnect).
pub fn ensure_windows_audio_config_with_retry(
    cfg: &AudioConfig,
    running: &AtomicBool,
    max_wait_ms: u64,
) -> Result<AudioApplyReport> {
    let deadline = Instant::now() + Duration::from_millis(max_wait_ms);
    loop {
        let report = ensure_windows_audio_config(cfg)?;
        if !cfg.ensure_mic_default || report.matched_mic.is_some() || Instant::now() >= deadline {
            return Ok(report);
        }
        if !running.load(Ordering::SeqCst) {
            return Ok(report);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        thread::sleep(rem.min(Duration::from_millis(250)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, name: &str) -> AudioEndpointInfo {
        AudioEndpointInfo {
            id: id.into(),
            name: name.into(),
            volume_percent: Some(60),
            muted: Some(false),
        }
    }

    #[test]
    fn pattern_matching_is_case_insensitive_and_ignores_empty() {
        let patterns = vec!["  ".into(), "Vibe Key".into(), "AU05".into()];
        assert!(matches_any_pattern("Headset (vibe key Hands-Free)", &patterns));
        assert!(matches_any_pattern("Microphone (au05)", &patterns));
        assert!(!matches_any_pattern("Microphone (USB Audio CODEC )", &patterns));
        assert!(!matches_any_pattern("Speakers (Realtek(R) Audio)", &[]));
    }

    #[test]
    fn select_mic_prefers_usb_over_hands_free_and_falls_back_to_bt() {
        let patterns = vec!["vibe key".into(), "au05".into()];
        let both = vec![
            ep("bt", "Headset (Vibe Key Hands-Free)"),
            ep("usb", "Microphone (AU05)"),
            ep("other", "Microphone (USB Audio CODEC )"),
        ];
        assert_eq!(select_mic_endpoint(&both, &patterns).unwrap().id, "usb");

        let bt_only = vec![
            ep("other", "Microphone (USB Audio CODEC )"),
            ep("bt", "Headset (Vibe Key Hands-Free)"),
        ];
        assert_eq!(select_mic_endpoint(&bt_only, &patterns).unwrap().id, "bt");

        let none = vec![ep("other", "Microphone (USB Audio CODEC )")];
        assert!(select_mic_endpoint(&none, &patterns).is_none());
    }

    #[test]
    fn select_fallback_render_avoids_vibekey_and_prefers_console() {
        let avoid = vec!["vibe key".into(), "au05".into()];
        let active = vec![
            ep("hfp", "Headset (Vibe Key Hands-Free)"),
            ep("usb", "Speakers (USB Audio CODEC )"),
            ep("rtk", "Speakers (Realtek(R) Audio)"),
        ];

        // Preserves Console speakers when only Communications is hijacked.
        let comm_hijacked = AudioDefaults {
            console: Some(ep("usb", "Speakers (USB Audio CODEC )")),
            multimedia: Some(ep("rtk", "Speakers (Realtek(R) Audio)")),
            communications: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
        };
        assert_eq!(
            select_fallback_render_endpoint(&comm_hijacked, &active, &avoid)
                .unwrap()
                .id,
            "usb"
        );

        // Falls back to Multimedia when Console is hijacked.
        let console_hijacked = AudioDefaults {
            console: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
            multimedia: Some(ep("rtk", "Speakers (Realtek(R) Audio)")),
            communications: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
        };
        assert_eq!(
            select_fallback_render_endpoint(&console_hijacked, &active, &avoid)
                .unwrap()
                .id,
            "rtk"
        );

        // Falls back to first active non-avoided device when both Console & Multimedia are hijacked.
        let both_hijacked = AudioDefaults {
            console: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
            multimedia: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
            communications: Some(ep("hfp", "Headset (Vibe Key Hands-Free)")),
        };
        assert_eq!(
            select_fallback_render_endpoint(&both_hijacked, &active, &avoid)
                .unwrap()
                .id,
            "usb"
        );

        // Returns None if only Vibe Key exists.
        let only_vk = vec![ep("hfp", "Headset (Vibe Key Hands-Free)")];
        assert!(select_fallback_render_endpoint(&both_hijacked, &only_vk, &avoid).is_none());
    }

    #[test]
    fn compute_target_volume_behavior() {
        assert_eq!(compute_target_volume(0, None), Some(80));
        assert_eq!(compute_target_volume(1, None), None);
        assert_eq!(compute_target_volume(60, None), None);

        assert_eq!(compute_target_volume(40, Some(75)), Some(75));
        assert_eq!(compute_target_volume(75, Some(75)), None);
        assert_eq!(compute_target_volume(90, Some(75)), None);
        assert_eq!(compute_target_volume(90, Some(150)), Some(100));
    }
}
