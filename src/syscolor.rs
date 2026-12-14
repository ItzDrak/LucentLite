//! Lleva el tema del dock a Windows: modo claro u oscuro, color de acento y color en Inicio. El menú Inicio, las
//! ventanas y los menús de Windows siguen siendo los originales (con toda su funcionalidad); solo cambian de color.
//!
//! La primera vez se guardan los valores que tenía el usuario en `windows_colors.json`; `restore()` los devuelve.

use std::collections::BTreeMap;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY, REG_DWORD, REG_VALUE_TYPE,
    RRF_RT_ANY,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

use crate::apps::wide;
use crate::gfx::Color;

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
const ACCENT: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent";
const DWM: &str = "Software\\Microsoft\\Windows\\DWM";
const DESKTOP: &str = "Control Panel\\Desktop";

/// Todo lo que se toca, para guardarlo y devolverlo tal cual.
const VALUES: &[(&str, &str)] = &[
    (PERSONALIZE, "AppsUseLightTheme"),
    (PERSONALIZE, "SystemUsesLightTheme"),
    (PERSONALIZE, "ColorPrevalence"),
    (ACCENT, "AccentPalette"),
    (ACCENT, "AccentColorMenu"),
    (ACCENT, "StartColorMenu"),
    (DWM, "AccentColor"),
    (DWM, "ColorizationColor"),
    (DWM, "ColorizationAfterglow"),
    (DESKTOP, "AutoColorization"),
];

fn backup_path() -> Option<std::path::PathBuf> {
    crate::taskbar::data_dir().map(|d| d.join("windows_colors.json"))
}

/// Valor crudo: (tipo, bytes). `None` si no existe.
pub(crate) fn read(key: &str, name: &str) -> Option<(u32, Vec<u8>)> {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        let mut size = 0u32;
        let mut ty = REG_VALUE_TYPE(0);
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_ANY, Some(&mut ty), None, Some(&mut size))
            .ok()
            .ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_ANY,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        buf.truncate(size as usize);
        Some((ty.0, buf))
    }
}

pub(crate) fn write(key: &str, name: &str, ty: u32, data: &[u8]) {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        let _ = RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            ty,
            Some(data.as_ptr() as *const _),
            data.len() as u32,
        );
    }
}

fn write_dword(key: &str, name: &str, v: u32) {
    write(key, name, REG_DWORD.0, &v.to_le_bytes());
}

pub(crate) fn delete(key: &str, name: &str) {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()));
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).filter_map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
}

/// Guarda los colores del usuario la primera vez (si ya hay copia, no la pisa).
fn backup() {
    let Some(p) = backup_path() else { return };
    if p.exists() {
        return;
    }
    let mut map: BTreeMap<String, Option<(u32, String)>> = BTreeMap::new();
    for (k, n) in VALUES {
        map.insert(format!("{k}|{n}"), read(k, n).map(|(t, d)| (t, hex(&d))));
    }
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(p, text);
    }
}

/// Devuelve los colores que tenía el usuario antes de que el dock los cambiara.
pub fn restore() {
    let Some(p) = backup_path() else { return };
    let Some(map) = std::fs::read_to_string(&p)
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, Option<(u32, String)>>>(&t).ok())
    else {
        return;
    };
    for (id, v) in map {
        let Some((k, n)) = id.split_once('|') else { continue };
        match v {
            Some((t, d)) => write(k, n, t, &unhex(&d)),
            None => delete(k, n),
        }
    }
    let _ = std::fs::remove_file(p);
    broadcast();
}


/// `true` si los colores de Windows ya los puso el dock (hay copia de los originales).
pub fn applied() -> bool {
    backup_path().is_some_and(|p| p.exists())
}

/// En otro hilo: avisar a todas las ventanas tarda (hasta 300 ms por cada una que no responde) y el dock no se
/// repinta mientras tanto.
fn broadcast() {
    std::thread::spawn(|| unsafe {
        let area = w!("ImmersiveColorSet");
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(area.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            300,
            None,
        );
    });
}

fn rgb(c: Color) -> (u8, u8, u8) {
    let f = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    (f(c.r), f(c.g), f(c.b))
}

fn mix((r, g, b): (u8, u8, u8), to: u8, t: f32) -> (u8, u8, u8) {
    let m = |v: u8| (v as f32 + (to as f32 - v as f32) * t).round() as u8;
    (m(r), m(g), m(b))
}

/// 0xAABBGGRR, como lo guarda Windows.
fn abgr((r, g, b): (u8, u8, u8)) -> u32 {
    0xff00_0000 | (b as u32) << 16 | (g as u32) << 8 | r as u32
}

/// Aplica a Windows el modo (`light`) y el acento. `tint_start`: Inicio y los menús de Windows toman el color del
/// acento (solo en modo oscuro, como en Configuración).
pub fn apply(light: bool, accent: Color, tint_start: bool) {
    backup();
    let mode = if light { 1 } else { 0 };
    write_dword(PERSONALIZE, "AppsUseLightTheme", mode);
    write_dword(PERSONALIZE, "SystemUsesLightTheme", mode);
    write_dword(PERSONALIZE, "ColorPrevalence", if tint_start && !light { 1 } else { 0 });
    // Sin esto, Windows vuelve a sacar el acento del fondo de pantalla.
    write(DESKTOP, "AutoColorization", windows::Win32::System::Registry::REG_SZ.0, &wide_bytes("0"));

    let base = rgb(accent);
    let shades = [
        mix(base, 255, 0.6),
        mix(base, 255, 0.4),
        mix(base, 255, 0.2),
        base,
        mix(base, 0, 0.2),
        mix(base, 0, 0.4),
        mix(base, 0, 0.6),
        mix(base, 0, 0.75),
    ];
    let palette: Vec<u8> = shades.iter().flat_map(|&(r, g, b)| [r, g, b, 0]).collect();
    write(ACCENT, "AccentPalette", REG_BINARY.0, &palette);
    write_dword(ACCENT, "AccentColorMenu", abgr(base));
    write_dword(ACCENT, "StartColorMenu", abgr(base));
    write_dword(DWM, "AccentColor", abgr(base));
    let argb = 0xc400_0000 | (base.0 as u32) << 16 | (base.1 as u32) << 8 | base.2 as u32;
    write_dword(DWM, "ColorizationColor", argb);
    write_dword(DWM, "ColorizationAfterglow", argb);
    broadcast();
}

fn wide_bytes(s: &str) -> Vec<u8> {
    wide(s).iter().flat_map(|c| c.to_le_bytes()).collect()
}
