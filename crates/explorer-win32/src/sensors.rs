//! Live Windows OS status sensors for the taskbar tray: Volume, Network, Battery, Keyboard/IME.

use windows::core::PCWSTR;
use windows::Win32::Globalization::{GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutNameW};

use crate::window::from_wide;
use crate::Win32Result;

/// Snapshot of live Windows OS tray indicators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemStatusSnapshot {
    /// Master speaker volume percentage (`0..=100`), or `None` if no audio device exists.
    pub volume_percent: Option<u8>,
    /// `true` when master audio endpoint is muted.
    pub muted: bool,
    /// `true` when network connectivity is present.
    pub network_connected: bool,
    /// Battery charge percentage (`0..=100`), or `None` on desktop PCs without a battery.
    pub battery_percent: Option<u8>,
    /// `true` when AC power is connected.
    pub battery_charging: bool,
    /// Short active keyboard language code (e.g. `"EN"`, `"HI"`).
    pub keyboard_layout: String,
}

/// Queries and controls built-in OS taskbar indicators (Core Audio, Network, Battery, Keyboard).
#[derive(Debug, Default)]
pub struct SystemSensors;

impl SystemSensors {
    /// Creates a new `SystemSensors` handle.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Captures a fresh snapshot of volume, network, battery, and keyboard layout.
    #[must_use]
    pub fn snapshot(&self) -> SystemStatusSnapshot {
        let (volume_percent, muted) = query_audio_state();
        let network_connected = query_network_connected();
        let (battery_percent, battery_charging) = query_battery_state();
        let keyboard_layout = query_keyboard_layout();

        SystemStatusSnapshot {
            volume_percent,
            muted,
            network_connected,
            battery_percent,
            battery_charging,
            keyboard_layout,
        }
    }

    /// Toggles mute on the default audio render endpoint and returns the new muted state.
    pub fn toggle_mute(&self) -> Win32Result<bool> {
        let endpoint = default_volume_endpoint()?;
        // SAFETY: Queries and updates mute state on valid `IAudioEndpointVolume`.
        unsafe {
            let currently_muted = endpoint.GetMute()?.as_bool();
            let next = !currently_muted;
            endpoint.SetMute(next, std::ptr::null())?;
            Ok(next)
        }
    }

    /// Adjusts master speaker volume by `delta_percent` (clamped `0..=100`) and returns new percent.
    pub fn adjust_volume(&self, delta_percent: i8) -> Win32Result<u8> {
        let endpoint = default_volume_endpoint()?;
        // SAFETY: Reads and updates scalar volume (`0.0..=1.0`) on valid `IAudioEndpointVolume`.
        unsafe {
            let cur = (endpoint.GetMasterVolumeLevelScalar()? * 100.0).round() as i16;
            let next = (cur + i16::from(delta_percent)).clamp(0, 100) as u8;
            endpoint.SetMasterVolumeLevelScalar(f32::from(next) / 100.0, std::ptr::null())?;
            Ok(next)
        }
    }
}

fn default_volume_endpoint() -> Win32Result<IAudioEndpointVolume> {
    // SAFETY: Standard Core Audio COM activation on initialized thread.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    // SAFETY: Retrieves default audio playback endpoint.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }?;
    // SAFETY: Activates `IAudioEndpointVolume` on the default render device.
    let vol: IAudioEndpointVolume = unsafe { device.Activate(CLSCTX_ALL, None) }?;
    Ok(vol)
}

fn query_audio_state() -> (Option<u8>, bool) {
    let Ok(endpoint) = default_volume_endpoint() else {
        return (None, false);
    };
    // SAFETY: Read-only Core Audio state queries.
    let pct = unsafe { endpoint.GetMasterVolumeLevelScalar() }
        .ok()
        .map(|v| (v.clamp(0.0, 1.0) * 100.0).round() as u8);
    let muted = unsafe { endpoint.GetMute() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    (pct, muted)
}

fn query_network_connected() -> bool {
    // SAFETY: Queries Windows `INetworkListManager` for connectivity.
    let Ok(mgr) = (unsafe {
        CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL)
    }) else {
        return false;
    };
    // SAFETY: Read-only connectivity check.
    unsafe { mgr.IsConnectedToInternet() }
        .or_else(|_| unsafe { mgr.IsConnected() })
        .map(|b| b.as_bool())
        .unwrap_or(false)
}

fn query_battery_state() -> (Option<u8>, bool) {
    let mut sps = SYSTEM_POWER_STATUS::default();
    // SAFETY: `GetSystemPowerStatus` writes into a stack-allocated `SYSTEM_POWER_STATUS`.
    if unsafe { GetSystemPowerStatus(&mut sps) }.is_err() {
        return (None, false);
    }
    let charging = sps.ACLineStatus == 1;
    // 128 = No system battery; 255 = Unknown percentage.
    let percent = if (sps.BatteryFlag & 128) != 0 || sps.BatteryLifePercent > 100 {
        None
    } else {
        Some(sps.BatteryLifePercent)
    };
    (percent, charging)
}

fn query_keyboard_layout() -> String {
    // SAFETY: Queries current thread's active keyboard layout HKL.
    let hkl = unsafe { GetKeyboardLayout(0) };
    let lang_id = (hkl.0 as usize & 0xFFFF) as u32;
    let mut locale_buf = [0u16; 85];
    // SAFETY: Converts LCID to BCP-47 locale name into stack buffer.
    let len = unsafe { LCIDToLocaleName(lang_id, Some(&mut locale_buf), 0) };
    if len > 0 {
        let mut iso_buf = [0u16; 16];
        // SAFETY: Queries ISO-639 two/three-letter language tag for the locale.
        let iso_len = unsafe {
            GetLocaleInfoEx(
                PCWSTR(locale_buf.as_ptr()),
                LOCALE_SISO639LANGNAME,
                Some(&mut iso_buf),
            )
        };
        if iso_len > 0 {
            let tag = from_wide(&iso_buf).to_ascii_uppercase();
            if !tag.is_empty() {
                return tag;
            }
        }
    }

    let mut kl_buf = [0u16; 9];
    // SAFETY: Fallback to raw KLID hex string (e.g. `"00000409"`).
    if unsafe { GetKeyboardLayoutNameW(&mut kl_buf) }.is_ok() {
        let s = from_wide(&kl_buf);
        if !s.is_empty() {
            return s;
        }
    }
    "EN".to_string()
}
