//! Host de la bandeja del sistema: recibe los íconos reales de las apps, igual que la barra de Windows.
//!
//! Cómo funciona (la misma técnica que RetroBar / ManagedShell): `Shell_NotifyIcon` busca la ventana de clase
//! `Shell_TrayWnd` y le manda un `WM_COPYDATA` con los datos del ícono. Creamos nuestra propia `Shell_TrayWnd`
//! por encima de la de Explorer, así los íconos llegan acá; y reenviamos todo a Explorer para que su barra siga al
//! día (si el dock se cierra o se cae, Windows ya tiene todos los íconos). Los mensajes que no son de íconos
//! (appbars, etc.) se reenvían a Explorer tal cual.
//!
//! Los clics se le pasan a la app con su propio mensaje de callback: el menú del clic derecho, la ventana que abre
//! el clic izquierdo, el doble clic y los tooltips son los de la app, como en la bandeja original.
//!
//! Consumo: solo hay trabajo cuando una app cambia su ícono. Nada de sondeos.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};

use windows::core::{w, GUID, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CopyIcon, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyWindow, FindWindowW, GetWindowThreadProcessId, IsWindow, PostMessageW, RegisterClassW,
    RegisterWindowMessageW, SendMessageTimeoutW, SendNotifyMessageW, SetWindowPos, HICON, HWND_BROADCAST,
    HWND_TOPMOST, MSGFLT_ALLOW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WM_APP, WM_COMMAND,
    WM_COPYDATA, WM_USER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::taskbar;

/// Aviso al dock: cambió algún ícono de la bandeja.
pub const WM_TRAY_CHANGED: u32 = WM_APP + 11;

const SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;
const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_STATE: u32 = 0x08;
const NIF_GUID: u32 = 0x20;
const NIF_SHOWTIP: u32 = 0x80;
const NIS_HIDDEN: u32 = 0x01;

pub const NIN_SELECT: u32 = WM_USER;
pub const NIN_POPUPOPEN: u32 = WM_USER + 6;
pub const NIN_POPUPCLOSE: u32 = WM_USER + 7;
const WM_CONTEXTMENU: u32 = 0x007B;

pub struct TrayIcon {
    /// Identificador propio, estable mientras el ícono exista.
    pub id: u64,
    hwnd: isize,
    uid: u32,
    guid: GUID,
    callback: u32,
    version: u32,
    pub icon: HICON,
    /// Cambia cada vez que la app cambia la imagen (para volver a convertirla solo entonces).
    pub icon_gen: u64,
    pub tip: String,
    pub show_tip: bool,
    pub hidden: bool,
    pid: u32,
    /// Ruta del ejecutable en minúsculas.
    pub exe: String,
    /// Dónde está dibujado (coordenadas de pantalla), para que la app ubique sus ventanas emergentes.
    pub rect: RECT,
}

impl TrayIcon {
    pub fn wants_popup(&self) -> bool {
        self.version >= 4 && !self.show_tip
    }
}

struct Host {
    hwnd: HWND,
    dock: HWND,
    icons: Vec<TrayIcon>,
    next_id: u64,
    /// Rectángulo del botón ^ (para íconos que no están a la vista).
    chevron: RECT,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

static HOST_HWND: AtomicIsize = AtomicIsize::new(0);
static PENDING: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(1);
/// Las apps vuelven a registrar sus íconos al recibir "TaskbarCreated". Lo enviamos nosotros al arrancar y al
/// salir; el dock no debe confundirlo con un reinicio de Explorer.
static OWN_BROADCAST_UNTIL: AtomicU64 = AtomicU64::new(0);
/// Cambia cuando se agrega o quita un ícono (no cuando solo cambia la imagen).
static STRUCTURE: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    unsafe { GetTickCount64() }
}

pub fn own_broadcast() -> bool {
    now() < OWN_BROADCAST_UNTIL.load(Ordering::Relaxed)
}

pub fn structure_gen() -> u64 {
    STRUCTURE.load(Ordering::Relaxed)
}

fn broadcast_taskbar_created() {
    OWN_BROADCAST_UNTIL.store(now() + 3000, Ordering::Relaxed);
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
    }
}

fn notify_dock(dock: HWND) {
    if !PENDING.swap(true, Ordering::AcqRel) {
        unsafe {
            let _ = PostMessageW(Some(dock), WM_TRAY_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

/// El dock procesó el aviso: los siguientes cambios vuelven a avisar.
pub fn ack() {
    PENDING.store(false, Ordering::Release);
}

fn exe_of(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if ok {
            String::from_utf16_lossy(&buf[..len as usize]).to_lowercase()
        } else {
            String::new()
        }
    }
}

/// Crea la ventana `Shell_TrayWnd` propia y pide a las apps que registren sus íconos.
pub fn start(dock: HWND) {
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let class = w!("Shell_TrayWnd");
        let wc = WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        // Apps con menos privilegios (p. ej. empaquetadas) también deben poder mandar sus íconos.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        HOST_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        HOST.with(|h| {
            *h.borrow_mut() = Some(Host { hwnd, dock, icons: Vec::new(), next_id: 1, chevron: RECT::default() })
        });
        ensure_on_top();
        broadcast_taskbar_created();
    }
}

/// Destruye la ventana y devuelve los íconos a Explorer.
pub fn stop() {
    let host = HOST.with(|h| h.borrow_mut().take());
    let Some(host) = host else { return };
    HOST_HWND.store(0, Ordering::SeqCst);
    unsafe {
        for icon in &host.icons {
            let _ = DestroyIcon(icon.icon);
        }
        let _ = DestroyWindow(host.hwnd);
    }
    broadcast_taskbar_created();
}

/// Nuestra ventana tiene que ser la primera `Shell_TrayWnd` que encuentre `FindWindow`.
pub fn ensure_on_top() {
    let ours = HWND(HOST_HWND.load(Ordering::SeqCst) as *mut _);
    if ours.is_invalid() {
        return;
    }
    unsafe {
        if FindWindowW(w!("Shell_TrayWnd"), None).ok() != Some(ours) {
            let _ = SetWindowPos(ours, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}

/// Explorer volvió a arrancar: recuperar el primer lugar y pedir los íconos de nuevo.
pub fn on_explorer_restarted() {
    if HOST_HWND.load(Ordering::SeqCst) == 0 {
        return;
    }
    ensure_on_top();
    broadcast_taskbar_created();
}

/// Lee los íconos (visibles) sin copiarlos.
pub fn with_icons<R>(f: impl FnOnce(&[TrayIcon]) -> R) -> Option<R> {
    HOST.with(|h| h.try_borrow().ok().and_then(|g| g.as_ref().map(|host| f(&host.icons))))
}

/// Quita íconos de apps que se cerraron sin avisar (como hace Explorer al pasar el mouse).
pub fn prune() -> bool {
    HOST.with(|h| {
        let Ok(mut g) = h.try_borrow_mut() else { return false };
        let Some(host) = g.as_mut() else { return false };
        let before = host.icons.len();
        host.icons.retain(|i| {
            let alive = unsafe { IsWindow(Some(HWND(i.hwnd as *mut _))).as_bool() };
            if !alive {
                unsafe {
                    let _ = DestroyIcon(i.icon);
                }
            }
            alive
        });
        let changed = host.icons.len() != before;
        if changed {
            STRUCTURE.fetch_add(1, Ordering::Relaxed);
        }
        changed
    })
}

/// El dock informa dónde dibujó cada ícono (y el botón ^).
pub fn set_rects(rects: &[(u64, RECT)], chevron: RECT) {
    HOST.with(|h| {
        if let Ok(mut g) = h.try_borrow_mut() {
            if let Some(host) = g.as_mut() {
                host.chevron = chevron;
                for icon in &mut host.icons {
                    icon.rect = rects.iter().find(|(id, _)| *id == icon.id).map(|(_, r)| *r).unwrap_or_default();
                }
            }
        }
    });
}

/// Le pasa a la app un evento del mouse sobre su ícono, con el formato que espera según su versión.
/// `(x, y)` es la posición del cursor en pantalla.
pub fn send(id: u64, msg: u32, x: i32, y: i32) {
    let target = with_icons(|icons| {
        icons.iter().find(|i| i.id == id).map(|i| (i.hwnd, i.uid, i.callback, i.version, i.pid))
    })
    .flatten();
    let Some((hwnd, uid, callback, version, pid)) = target else { return };
    if callback == 0 {
        return;
    }
    let (wparam, lparam) = if version >= 4 {
        let wp = ((y as u16 as usize) << 16) | (x as u16 as usize);
        let lp = ((uid as u16 as isize) << 16) | (msg as u16 as isize);
        (WPARAM(wp), LPARAM(lp))
    } else {
        (WPARAM(uid as usize), LPARAM(msg as isize))
    };
    unsafe {
        // La app tiene que poder traer su menú o su ventana al frente.
        let _ = AllowSetForegroundWindow(pid);
        let _ = SendNotifyMessageW(HWND(hwnd as *mut _), callback, wparam, lparam);
    }
}

/// Secuencias completas, como las manda Explorer.
pub fn left_click(id: u64, x: i32, y: i32, double: bool) {
    let modern = with_icons(|icons| icons.iter().find(|i| i.id == id).map(|i| i.version >= 3)).flatten().unwrap_or(false);
    if double {
        send(id, 0x0203 /* WM_LBUTTONDBLCLK */, x, y);
        send(id, 0x0202 /* WM_LBUTTONUP */, x, y);
    } else {
        send(id, 0x0202, x, y);
        if modern {
            send(id, NIN_SELECT, x, y);
        }
    }
}

pub fn right_click(id: u64, x: i32, y: i32) {
    let modern = with_icons(|icons| icons.iter().find(|i| i.id == id).map(|i| i.version >= 3)).flatten().unwrap_or(false);
    send(id, 0x0205 /* WM_RBUTTONUP */, x, y);
    if modern {
        send(id, WM_CONTEXTMENU, x, y);
    }
}

// ------------------------------------------------------------------------------------------ mensajes

fn forward(msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(explorer) = taskbar::explorer_tray() else { return LRESULT(0) };
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(explorer, msg, wparam, lparam, SMTO_ABORTIFHUNG, 4000, Some(&mut result));
    }
    LRESULT(result as isize)
}

fn u32_at(data: &[u8], off: usize) -> Option<u32> {
    data.get(off..off + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn guid_at(data: &[u8], off: usize) -> Option<GUID> {
    let b = data.get(off..off + 16)?;
    Some(GUID::from_values(
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
        [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
    ))
}

fn wstr_at(data: &[u8], off: usize, chars: usize) -> Option<String> {
    let b = data.get(off..off + chars * 2)?;
    let units: Vec<u16> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    Some(String::from_utf16_lossy(&units))
}

/// `SHELLTRAYDATA` = firma (4) + mensaje NIM_* (4) + `NOTIFYICONDATAW` en formato de 32 bits.
fn handle_notify(data: &[u8]) -> bool {
    if u32_at(data, 0) != Some(SIGNATURE) {
        return false;
    }
    let Some(message) = u32_at(data, 4) else { return false };
    let nid = &data[8.min(data.len())..];
    let (Some(hwnd), Some(uid), Some(flags)) = (u32_at(nid, 4), u32_at(nid, 8), u32_at(nid, 12)) else { return false };
    let hwnd = hwnd as i32 as isize;
    let guid = if flags & NIF_GUID != 0 { guid_at(nid, 936).unwrap_or_default() } else { GUID::zeroed() };

    HOST.with(|h| {
        let Ok(mut g) = h.try_borrow_mut() else { return false };
        let Some(host) = g.as_mut() else { return false };
        let pos = host.icons.iter().position(|i| {
            if guid != GUID::zeroed() && i.guid != GUID::zeroed() {
                i.guid == guid
            } else {
                i.hwnd == hwnd && i.uid == uid
            }
        });
        let dock = host.dock;
        let ok = match message {
            NIM_ADD | NIM_MODIFY => {
                let index = match pos {
                    Some(p) => p,
                    // Una app que se registró antes que nosotros y no respondió a "TaskbarCreated" (p. ej. por
                    // correr con permisos elevados) aparece cuando actualiza su ícono: se adopta si trae imagen.
                    None if message == NIM_MODIFY && flags & NIF_ICON == 0 => return false,
                    None => {
                        let mut pid = 0u32;
                        unsafe {
                            GetWindowThreadProcessId(HWND(hwnd as *mut _), Some(&mut pid));
                        }
                        let id = host.next_id;
                        host.next_id += 1;
                        host.icons.push(TrayIcon {
                            id,
                            hwnd,
                            uid,
                            guid,
                            callback: 0,
                            version: 0,
                            icon: HICON::default(),
                            icon_gen: 0,
                            tip: String::new(),
                            show_tip: false,
                            hidden: false,
                            pid,
                            exe: exe_of(pid),
                            rect: RECT::default(),
                        });
                        STRUCTURE.fetch_add(1, Ordering::Relaxed);
                        host.icons.len() - 1
                    }
                };
                let icon = &mut host.icons[index];
                icon.hwnd = hwnd;
                icon.uid = uid;
                if flags & NIF_MESSAGE != 0 {
                    icon.callback = u32_at(nid, 16).unwrap_or(0);
                }
                if flags & NIF_ICON != 0 {
                    let source = HICON(u32_at(nid, 20).unwrap_or(0) as i32 as isize as *mut _);
                    let copy = if source.is_invalid() { HICON::default() } else { unsafe { CopyIcon(source).unwrap_or_default() } };
                    if !icon.icon.is_invalid() {
                        unsafe {
                            let _ = DestroyIcon(icon.icon);
                        }
                    }
                    icon.icon = copy;
                    icon.icon_gen = GEN.fetch_add(1, Ordering::Relaxed);
                }
                if flags & NIF_TIP != 0 {
                    icon.tip = wstr_at(nid, 24, 128).unwrap_or_default();
                }
                icon.show_tip = flags & NIF_SHOWTIP != 0;
                if flags & NIF_STATE != 0 {
                    let state = u32_at(nid, 280).unwrap_or(0);
                    let mask = u32_at(nid, 284).unwrap_or(0);
                    if mask & NIS_HIDDEN != 0 {
                        icon.hidden = state & NIS_HIDDEN != 0;
                        STRUCTURE.fetch_add(1, Ordering::Relaxed);
                    }
                }
                true
            }
            NIM_DELETE => match pos {
                Some(p) => {
                    let icon = host.icons.remove(p);
                    unsafe {
                        let _ = DestroyIcon(icon.icon);
                    }
                    STRUCTURE.fetch_add(1, Ordering::Relaxed);
                    true
                }
                None => false,
            },
            NIM_SETVERSION => match pos {
                Some(p) => {
                    host.icons[p].version = u32_at(nid, 800).unwrap_or(0);
                    true
                }
                None => false,
            },
            _ => true, // NIM_SETFOCUS
        };
        notify_dock(dock);
        ok
    })
}

/// `Shell_NotifyIconGetRect`: la app pregunta dónde está su ícono para ubicar su ventana.
fn icon_rect(data: &[u8]) -> Option<LRESULT> {
    if u32_at(data, 0) != Some(SIGNATURE) {
        return None;
    }
    let corner = u32_at(data, 4)?;
    let hwnd = u32_at(data, 16)? as i32 as isize;
    let uid = u32_at(data, 20)?;
    let guid = guid_at(data, 24).unwrap_or_default();
    HOST.with(|h| {
        let g = h.try_borrow().ok()?;
        let host = g.as_ref()?;
        let icon = host.icons.iter().find(|i| {
            (guid != GUID::zeroed() && i.guid == guid) || (i.hwnd == hwnd && i.uid == uid)
        })?;
        let r = if icon.rect.right > icon.rect.left { icon.rect } else { host.chevron };
        if r.right <= r.left {
            return None;
        }
        let (x, y) = if corner == 1 { (r.left, r.top) } else { (r.right, r.bottom) };
        Some(LRESULT((((y as u16 as u32) << 16) | x as u16 as u32) as isize))
    })
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            let data: &[u8] = if cds.lpData.is_null() || cds.cbData == 0 {
                &[]
            } else {
                std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
            };
            match cds.dwData {
                1 => {
                    let ok = handle_notify(data);
                    // Explorer también se entera: si el dock se cierra, sigue teniendo todos los íconos.
                    forward(msg, wparam, lparam);
                    LRESULT(ok as isize)
                }
                3 => icon_rect(data).unwrap_or_else(|| forward(msg, wparam, lparam)),
                // 0 = appbars (SHAppBarMessage), y cualquier otro: los atiende Explorer.
                _ => forward(msg, wparam, lparam),
            }
        }
        m if m == WM_COMMAND || (WM_USER..0xC000).contains(&m) => forward(msg, wparam, lparam),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
