//! Oculta y restaura la barra de tareas de Windows sin romper nada.
//!
//! Reglas de seguridad (ideas tomadas de Lucent, MIT):
//! * El estado original (auto-ocultar sí/no) se guarda una sola vez, antes de tocar nada, y se escribe en
//!   `%APPDATA%\LucentLite\taskbar_state.txt`. Si el proceso muere sin restaurar, el siguiente arranque
//!   (o `lucent-lite.exe --restore`) lo repara.
//! * `show_native()` es idempotente y no usa locks: se puede llamar desde el panic hook.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABM_REMOVE, ABM_SETSTATE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId, ShowWindow, SW_HIDE, SW_SHOWNA};

const ABS_AUTOHIDE: u32 = 0x1;
const ABS_ALWAYSONTOP: u32 = 0x2;

static ORIGINAL: AtomicU32 = AtomicU32::new(u32::MAX);
static MODIFIED: AtomicBool = AtomicBool::new(false);
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// HWND del appbar del dock, para borrarlo si el proceso muere (Explorer guarda la franja reservada).
static APPBAR: AtomicIsize = AtomicIsize::new(0);

pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("LucentLite"))
}

fn state_file() -> Option<PathBuf> {
    data_dir().map(|d| d.join("taskbar_state.txt"))
}

fn persist() {
    let Some(path) = state_file() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!("{}\n{}\n", ORIGINAL.load(Ordering::SeqCst), APPBAR.load(Ordering::SeqCst));
    let _ = std::fs::write(path, text);
}

fn clear_persisted() {
    if let Some(path) = state_file() {
        let _ = std::fs::remove_file(path);
    }
}

fn read_persisted() -> Option<(u32, isize)> {
    let text = std::fs::read_to_string(state_file()?).ok()?;
    let mut lines = text.lines();
    let state = lines.next()?.trim().parse().ok()?;
    let appbar = lines.next().and_then(|l| l.trim().parse().ok()).unwrap_or(0);
    Some((state, appbar))
}

/// La `Shell_TrayWnd` de Explorer. El dock crea otra con el mismo nombre (para recibir los íconos de la bandeja),
/// así que se descartan las de este proceso.
pub fn explorer_tray() -> Option<HWND> {
    let own = std::process::id();
    let mut after: Option<HWND> = None;
    unsafe {
        for _ in 0..8 {
            let h = FindWindowExW(None, after, w!("Shell_TrayWnd"), None).ok().filter(|h| !h.is_invalid())?;
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != own {
                return Some(h);
            }
            after = Some(h);
        }
    }
    None
}

/// `Shell_TrayWnd` (principal) y cada `Shell_SecondaryTrayWnd`.
pub fn taskbars() -> Vec<HWND> {
    let mut out = Vec::new();
    unsafe {
        if let Some(primary) = explorer_tray() {
            out.push(primary);
        }
        let mut after: Option<HWND> = None;
        for _ in 0..32 {
            match FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
                Ok(h) if !h.is_invalid() => {
                    out.push(h);
                    after = Some(h);
                }
                _ => break,
            }
        }
    }
    out
}

fn tray_data() -> APPBARDATA {
    let primary = explorer_tray().unwrap_or_default();
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: primary, ..Default::default() }
}

fn get_state() -> u32 {
    let mut abd = tray_data();
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32 }
}

fn set_state(state: u32) {
    let mut abd = tray_data();
    abd.lParam = LPARAM(state as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

fn set_visible(visible: bool) {
    for h in taskbars() {
        unsafe {
            let _ = ShowWindow(h, if visible { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

fn remove_appbar(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let mut abd = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        hWnd: HWND(hwnd as *mut core::ffi::c_void),
        rc: RECT::default(),
        ..Default::default()
    };
    unsafe {
        SHAppBarMessage(ABM_REMOVE, &mut abd);
    }
}

/// Antes de cualquier cambio. Si una sesión anterior murió sin restaurar, repara primero.
pub fn init() {
    if let Some((previous, appbar)) = read_persisted() {
        remove_appbar(appbar);
        set_visible(true);
        if get_state() & ABS_AUTOHIDE != previous & ABS_AUTOHIDE {
            set_state(previous);
        }
        ORIGINAL.store(previous, Ordering::SeqCst);
    } else {
        ORIGINAL.store(get_state() & (ABS_AUTOHIDE | ABS_ALWAYSONTOP), Ordering::SeqCst);
    }
}

/// El dock registró (o quitó) su appbar.
pub fn set_appbar(hwnd: HWND) {
    APPBAR.store(hwnd.0 as isize, Ordering::SeqCst);
    if MODIFIED.load(Ordering::SeqCst) {
        persist();
    }
}

/// Oculta la barra de Windows: auto-ocultar (libera el área de trabajo) + ventana oculta.
pub fn hide_native() {
    let original = ORIGINAL.load(Ordering::SeqCst);
    if original == u32::MAX {
        return;
    }
    MODIFIED.store(true, Ordering::SeqCst);
    HIDDEN.store(true, Ordering::SeqCst);
    persist();
    if get_state() & ABS_AUTOHIDE == 0 {
        set_state(ABS_AUTOHIDE | (original & ABS_ALWAYSONTOP));
    }
    set_visible(false);
}

/// Devuelve la barra de Windows tal como estaba. Idempotente, sin locks.
pub fn show_native() {
    HIDDEN.store(false, Ordering::SeqCst);
    remove_appbar(APPBAR.swap(0, Ordering::SeqCst));
    set_visible(true);
    if MODIFIED.swap(false, Ordering::SeqCst) {
        let original = ORIGINAL.load(Ordering::SeqCst);
        if original != u32::MAX && get_state() & ABS_AUTOHIDE != original & ABS_AUTOHIDE {
            set_state(original);
        }
    }
    // Sin Explorer (apagado) el cambio no llegó: el archivo queda y el próximo arranque lo aplica.
    if !taskbars().is_empty() {
        clear_persisted();
    }
}

/// Windows vuelve a mostrar la barra (p. ej. al abrir Inicio): ocultarla de nuevo.
pub fn on_window_shown(hwnd: HWND) {
    if !HIDDEN.load(Ordering::SeqCst) {
        return;
    }
    if taskbars().contains(&hwnd) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}
