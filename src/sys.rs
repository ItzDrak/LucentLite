//! Widgets de sistema: CPU, RAM, idioma del teclado y volumen.
//! CPU y RAM solo se leen (cada 2 s) si el widget está activo; el volumen avisa por evento.

use windows::core::implement;
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND};
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GetBestInterface, GetIfEntry2, GetNetworkConnectivityHint,
    NotifyNetworkConnectivityHintChange, MIB_IF_ROW2,
};
use windows::Win32::NetworkManagement::WiFi::{
    wlan_interface_state_connected, wlan_intf_opcode_current_connection, WlanCloseHandle, WlanEnumInterfaces,
    WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST,
};
use windows::Win32::Networking::WinSock::{
    NetworkConnectivityLevelHintConstrainedInternetAccess, NetworkConnectivityLevelHintHidden,
    NetworkConnectivityLevelHintInternetAccess, NetworkConnectivityLevelHintNone, NetworkConnectivityLevelHintUnknown,
    NL_NETWORK_CONNECTIVITY_HINT,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::Globalization::{GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SISO639LANGNAME2};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;
use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout;
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

#[derive(Default)]
pub struct Cpu {
    last: Option<(u64, u64)>,
    pub percent: f32,
}

impl Cpu {
    pub fn sample(&mut self) {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe {
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_err() {
                return;
            }
        }
        let total = ft(&kernel) + ft(&user);
        let idle = ft(&idle);
        if let Some((t0, i0)) = self.last {
            let dt = total.saturating_sub(t0);
            if dt > 0 {
                self.percent = (1.0 - idle.saturating_sub(i0) as f32 / dt as f32).clamp(0.0, 1.0) * 100.0;
            }
        }
        self.last = Some((total, idle));
    }
}

pub fn ram_percent() -> f32 {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe {
        if GlobalMemoryStatusEx(&mut m).is_ok() {
            return m.dwMemoryLoad as f32;
        }
    }
    0.0
}

/// Idioma del teclado de la ventana activa, en 3 letras ("SPA", "ENG").
pub fn keyboard_language(foreground: HWND) -> String {
    unsafe {
        let thread = GetWindowThreadProcessId(foreground, None);
        let hkl = GetKeyboardLayout(thread);
        let lang = (hkl.0 as usize & 0xffff) as u32;
        let mut name = [0u16; 85];
        let len = LCIDToLocaleName(lang, Some(&mut name), 0);
        if len <= 0 {
            return String::new();
        }
        let mut out = [0u16; 16];
        let n = GetLocaleInfoEx(windows::core::PCWSTR(name.as_ptr()), LOCALE_SISO639LANGNAME2, Some(&mut out));
        if n <= 1 {
            return String::new();
        }
        String::from_utf16_lossy(&out[..(n - 1) as usize]).to_uppercase()
    }
}

// ------------------------------------------------------------------------------------------ red

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Net {
    #[default]
    Unknown,
    /// Sin conexión.
    Offline,
    /// Cable; `false` = conectado pero sin internet.
    Ethernet(bool),
    /// Wi-Fi con barras de señal (1..=4); `false` = sin internet.
    Wifi(u8, bool),
}

/// Windows avisa cuando cambia la conectividad (en un hilo del sistema): solo despertamos al dock.
unsafe extern "system" fn on_network_change(_: *const core::ffi::c_void, _: NL_NETWORK_CONNECTIVITY_HINT) {
    crate::widgets::notify_system();
}

/// Suscripción a cambios de red; se cancela al soltarla.
pub struct NetWatch(HANDLE);

impl NetWatch {
    pub fn new() -> Option<NetWatch> {
        let mut handle = HANDLE::default();
        let err = unsafe { NotifyNetworkConnectivityHintChange(Some(on_network_change), None, false, &mut handle) };
        (err.0 == 0).then_some(NetWatch(handle))
    }
}

impl Drop for NetWatch {
    fn drop(&mut self) {
        unsafe {
            let _ = CancelMibChangeNotify2(self.0);
        }
    }
}

/// Calidad de la señal del Wi-Fi conectado (0..100).
fn wifi_quality() -> Option<u32> {
    unsafe {
        let mut version = 0u32;
        let mut client = HANDLE::default();
        if WlanOpenHandle(2, None, &mut version, &mut client) != 0 {
            return None;
        }
        let mut result = None;
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        if WlanEnumInterfaces(client, None, &mut list) == 0 && !list.is_null() {
            let count = (*list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), count);
            for item in items {
                if item.isState != wlan_interface_state_connected {
                    continue;
                }
                let mut size = 0u32;
                let mut data: *mut core::ffi::c_void = std::ptr::null_mut();
                if WlanQueryInterface(client, &item.InterfaceGuid, wlan_intf_opcode_current_connection, None, &mut size, &mut data, None) == 0
                    && !data.is_null()
                {
                    let attrs = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
                    result = Some(attrs.wlanAssociationAttributes.wlanSignalQuality);
                    WlanFreeMemory(data);
                    break;
                }
            }
            WlanFreeMemory(list as *const _);
        }
        WlanCloseHandle(client, None);
        result
    }
}

pub fn network() -> Net {
    unsafe {
        let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
        if GetNetworkConnectivityHint(&mut hint).0 != 0 {
            return Net::Unknown;
        }
        let level = hint.ConnectivityLevel;
        if level == NetworkConnectivityLevelHintNone || level == NetworkConnectivityLevelHintHidden {
            return Net::Offline;
        }
        let internet = level == NetworkConnectivityLevelHintInternetAccess
            || level == NetworkConnectivityLevelHintConstrainedInternetAccess
            || level == NetworkConnectivityLevelHintUnknown;
        // Interfaz por la que sale el tráfico hacia internet (1.1.1.1).
        let mut index = 0u32;
        let wifi = if GetBestInterface(u32::from_ne_bytes([1, 1, 1, 1]), &mut index) == 0 {
            let mut row = MIB_IF_ROW2 { InterfaceIndex: index, ..Default::default() };
            GetIfEntry2(&mut row).0 == 0 && row.Type == 71 // IF_TYPE_IEEE80211
        } else {
            false
        };
        if wifi {
            let q = wifi_quality().unwrap_or(100);
            let bars = match q {
                0..=24 => 1,
                25..=49 => 2,
                50..=74 => 3,
                _ => 4,
            };
            Net::Wifi(bars, internet)
        } else {
            Net::Ethernet(internet)
        }
    }
}

// ------------------------------------------------------------------------------------------ transparencia

/// "Efectos de transparencia" de Windows (Configuración > Personalización > Colores). Si están apagados, Windows
/// pinta el desenfoque y el acrílico como un rectángulo negro.
pub fn transparency_enabled() -> bool {
    let mut v = 1u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            windows::core::w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut size),
        );
    }
    v != 0
}

/// Modo claro de Windows para la barra de tareas (Configuración > Personalización > Colores).
pub fn system_light() -> bool {
    let mut v = 0u32;
    let mut size = 4u32;
    unsafe {
        let _ = RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            windows::core::w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut size),
        );
    }
    v != 0
}

// ------------------------------------------------------------------------------------------ batería

/// (porcentaje, cargando). `None` en equipos sin batería.
pub fn battery() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe {
        GetSystemPowerStatus(&mut s).ok()?;
    }
    // 128 = sin batería, 255 = desconocido.
    if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

// ------------------------------------------------------------------------------------------ volumen

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeEvents;

impl IAudioEndpointVolumeCallback_Impl for VolumeEvents_Impl {
    fn OnNotify(&self, _data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        crate::widgets::notify_public();
        Ok(())
    }
}

pub struct Volume {
    endpoint: IAudioEndpointVolume,
    callback: IAudioEndpointVolumeCallback,
}

impl Volume {
    pub fn new() -> Option<Volume> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
            let endpoint: IAudioEndpointVolume = device.Activate(CLSCTX_ALL, None).ok()?;
            let callback: IAudioEndpointVolumeCallback = VolumeEvents.into();
            endpoint.RegisterControlChangeNotify(&callback).ok()?;
            Some(Volume { endpoint, callback })
        }
    }

    /// (nivel 0..100, silenciado)
    pub fn level(&self) -> (f32, bool) {
        unsafe {
            let level = self.endpoint.GetMasterVolumeLevelScalar().unwrap_or(0.0);
            let muted = self.endpoint.GetMute().map(|m| m.as_bool()).unwrap_or(false);
            ((level * 100.0).round(), muted)
        }
    }

    pub fn step(&self, delta: f32) {
        unsafe {
            let level = self.endpoint.GetMasterVolumeLevelScalar().unwrap_or(0.0);
            let _ = self.endpoint.SetMasterVolumeLevelScalar((level + delta / 100.0).clamp(0.0, 1.0), std::ptr::null());
        }
    }

    pub fn toggle_mute(&self) {
        unsafe {
            let muted = self.endpoint.GetMute().map(|m| m.as_bool()).unwrap_or(false);
            let _ = self.endpoint.SetMute(!muted, std::ptr::null());
        }
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        unsafe {
            let _ = self.endpoint.UnregisterControlChangeNotify(&self.callback);
        }
    }
}
