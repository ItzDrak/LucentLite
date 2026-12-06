//! Qué íconos de la bandeja se muestran junto al reloj y cuáles quedan detrás de `^`.
//!
//! Igual que Windows 11: en `HKCU\Control Panel\NotifyIconSettings\<id>` cada app que tuvo un ícono guarda su
//! `ExecutablePath` y `IsPromoted` (1 = visible en la barra, lo que se elige en Configuración > Personalización >
//! Barra de tareas). Solo se lee el registro, y solo cuando aparece o desaparece un ícono.

use std::collections::HashSet;

use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD,
    RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};

/// "{6D809377-...}\Steam\steam.exe" -> "C:\Program Files\Steam\steam.exe".
fn resolve_known_folder(path: &str) -> String {
    if !path.starts_with('{') || path.len() < 39 {
        return path.to_string();
    }
    let guid_text = &path[1..37];
    let Ok(value) = u128::from_str_radix(&guid_text.replace('-', ""), 16) else { return path.to_string() };
    let guid = GUID::from_u128(value);
    unsafe {
        let Ok(folder) = SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None) else { return path.to_string() };
        let base = folder.to_string().unwrap_or_default();
        CoTaskMemFree(Some(folder.0 as *const _));
        format!("{}{}", base, &path[38..])
    }
}

fn reg_string(key: HKEY, subkey: &[u16], value: PCWSTR) -> Option<String> {
    unsafe {
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let err = RegGetValueW(
            key,
            PCWSTR(subkey.as_ptr()),
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        );
        if err.is_err() {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn reg_dword(key: HKEY, subkey: &[u16], value: PCWSTR) -> Option<u32> {
    unsafe {
        let mut v = 0u32;
        let mut size = 4u32;
        let err = RegGetValueW(
            key,
            PCWSTR(subkey.as_ptr()),
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut _ as *mut _),
            Some(&mut size),
        );
        err.is_ok().then_some(v)
    }
}

/// Rutas (en minúsculas) de los ejecutables cuyo ícono Windows muestra en la barra.
pub fn promoted() -> HashSet<String> {
    let mut out = HashSet::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Control Panel\\NotifyIconSettings"), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        for index in 0..1024u32 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, index, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                break;
            }
            let subkey: Vec<u16> = name[..len as usize].iter().copied().chain(std::iter::once(0)).collect();
            if reg_dword(key, &subkey, w!("IsPromoted")) != Some(1) {
                continue;
            }
            if let Some(raw) = reg_string(key, &subkey, w!("ExecutablePath")) {
                out.insert(resolve_known_folder(&raw).to_lowercase());
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}
