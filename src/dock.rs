//! La ventana del dock: cápsula de vidrio flotante con Inicio, apps, widgets y reloj, al estilo de Lucent.
//!
//! Consumo: un solo hilo de interfaz que duerme en `GetMessageW`. Se despierta por eventos del sistema (ventanas,
//! foco, música, volumen), por el mouse sobre el dock y una vez por minuto para el reloj. CPU/RAM se leen cada 2 s
//! solo si esos widgets están activos. Nada de animaciones continuas ni captura de pantalla.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{w, Result, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateRoundRectRgn, DeleteObject, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromPoint,
    ScreenToClient, SetWindowRgn, HDC, MONITORINFO, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount64};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
use windows::Win32::UI::Controls::{BeginBufferedPaint, EndBufferedPaint, BPBF_TOPDOWNDIB, BPPF_ERASE, BP_PAINTPARAMS, MARGINS};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, RegisterHotKey, SendInput, TrackMouseEvent, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, TME_LEAVE, TRACKMOUSEEVENT, VIRTUAL_KEY, VK_LWIN,
    VK_SPACE,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ShellExecuteW, ABE_BOTTOM, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP,
    ABN_POSCHANGED, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetMessageW, GetWindowThreadProcessId, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterShellHookWindow, RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowPos,
    ShowWindow, TrackPopupMenu, TranslateMessage, EVENT_OBJECT_SHOW, HMENU, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE,
    SetMenuItemInfoW, MENUITEMINFOW, MIIM_BITMAP, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_CENTERALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINEVENT_OUTOFCONTEXT, WM_ACTIVATE, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION, WM_ERASEBKGND, WM_HOTKEY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_SETTINGCHANGE, GetCursorPos, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONUP, WM_TIMER,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::apps;
use crate::config::{self, Backdrop, Config, Size, Theme};
use crate::jumplist;
use crate::gfx::{inset, rect, rgba, with_alpha, Color, Fonts, Gfx};
use crate::notify::{self, WM_TRAY_CHANGED};
use crate::sys::{self, Cpu, NetWatch, Volume};
use crate::taskbar;
use crate::tray;
use crate::widgets::{self, ClaudeState, ClaudeStatus, MediaCmd, MediaState, WM_DATA, WM_SYSTEM};

const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_APPBAR: u32 = WM_APP + 1;
const WM_TOGGLE_PAUSE: u32 = WM_APP + 2;
mod preview;
use preview::{Preview, TIMER_PREVIEW_HIDE, TIMER_PREVIEW_SHOW};

const TIMER_CLOCK: usize = 1;
const TIMER_REFRESH: usize = 2;
const TIMER_SYS: usize = 3;
const TIMER_TRAYHOST: usize = 4;
const HOTKEY_QUIT: i32 = 1;
const HOTKEY_PAUSE: i32 = 2;

/// Separación entre el dock y los bordes de la pantalla (px lógicos).
const MARGIN: f32 = 8.0;
const RED: u32 = 0xff453a;
const GREEN: u32 = 0x30d158;
const ORANGE: u32 = 0xff9f0a;
const CLAUDE_ORANGE: u32 = 0xd97757;

static SHELL_MSG: AtomicU32 = AtomicU32::new(u32::MAX);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(u32::MAX);

#[derive(Clone, Copy, PartialEq, Debug)]
enum W {
    Search,
    Media,
    Claude,
    Calendar,
    Cpu,
    Ram,
    Volume,
    Language,
    Tray,
    System,
    Clock,
}

impl W {
    fn parse(s: &str) -> Option<W> {
        Some(match s {
            "search" => W::Search,
            "media" => W::Media,
            "claude" => W::Claude,
            "calendar" => W::Calendar,
            "cpu" => W::Cpu,
            "ram" => W::Ram,
            "volume" => W::Volume,
            "language" => W::Language,
            "tray" => W::Tray,
            "system" => W::System,
            "clock" => W::Clock,
            _ => return None,
        })
    }
    /// Las tarjetas anchas (2x1) van a continuación de las apps; las chicas, a la derecha.
    fn wide(self) -> bool {
        matches!(self, W::Search | W::Media | W::Claude | W::Calendar)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Start,
    App(usize),
    Widget(W),
    MediaToggle,
    MediaNext,
    /// Ícono de la bandeja junto al reloj (id del host).
    TrayIcon(u64),
}

/// A qué corresponde el tooltip que se está mostrando.
#[derive(Clone, Copy, PartialEq, Debug)]
enum TipKey {
    App(usize),
    Tray(u64),
    System,
}

struct Hit {
    rect: D2D_RECT_F,
    action: Action,
}

struct App {
    key: String,
    path: String,
    name: String,
    windows: Vec<HWND>,
}

enum After {
    Nothing,
    Launch(String),
    Open(String),
    Pause,
    Quit,
    TrayToggle,
}

/// Panel de `^`: los íconos de la bandeja que no están junto al reloj, en una grilla como la de Windows 11.
struct TrayPanel {
    hwnd: HWND,
    open: bool,
    closed_at: u64,
    items: Vec<u64>,
    hover: Option<usize>,
    pressed: Option<usize>,
    cell: f32,
    pad: f32,
    cols: usize,
    w: i32,
    h: i32,
    x: i32,
    y: i32,
}

struct Dock {
    hwnd: HWND,
    preview: Preview,
    gfx: Gfx,
    cfg: Config,
    theme: Theme,
    size: Size,
    accent: Color,
    fonts: Option<Fonts>,
    scale: f32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    region: (i32, i32),
    apps: Vec<App>,
    order: Vec<String>,
    icons: HashMap<String, Option<ID2D1Bitmap>>,
    lnk_cache: apps::PinCache,
    exe_cache: HashMap<isize, String>,
    /// AppID de cada acceso anclado sin ejecutable y de las ventanas que se compararon con ellos.
    lnk_ids: HashMap<PathBuf, Option<String>>,
    win_ids: HashMap<isize, Option<String>>,
    /// Nombre visible de las apps abiertas que no están ancladas.
    names: HashMap<String, String>,
    hits: Vec<Hit>,
    sep_x: Option<f32>,
    hover: Option<Action>,
    pressed: Option<Action>,
    tracking: bool,
    fg_at_down: HWND,
    active: HWND,
    paused: bool,
    fullscreen: bool,
    hook: Option<HWINEVENTHOOK>,
    // widgets
    media: MediaState,
    art: Option<(u64, Option<ID2D1Bitmap>, Option<ID2D1Bitmap>)>,
    claude: ClaudeState,
    event: Option<widgets::CalEvent>,
    calendar_url: String,
    cpu: Cpu,
    ram: f32,
    lang: String,
    volume: Option<Volume>,
    start_bmp: Option<ID2D1Bitmap>,
    // bandeja del sistema (íconos reales de las apps)
    tray_inline: Vec<u64>,
    tray_bmps: HashMap<u64, (u64, Option<ID2D1Bitmap>)>,
    tray_promoted: HashSet<String>,
    tray_structure: u64,
    tray_sig: Vec<(u64, u64)>,
    /// Último clic izquierdo en un ícono de la bandeja (id, momento), para detectar el doble clic.
    tray_last_click: (u64, u64),
    /// Ícono al que se le mandó NIN_POPUPOPEN.
    tray_popup: Option<u64>,
    // red, volumen y batería
    net: sys::Net,
    battery: Option<(u8, bool)>,
    netwatch: Option<NetWatch>,
    // ventanas emergentes
    tip: HWND,
    tip_for: Option<TipKey>,
    tray: TrayPanel,
}

thread_local! {
    static DOCK: RefCell<Option<Dock>> = const { RefCell::new(None) };
}

fn loword(l: LPARAM) -> i32 {
    (l.0 & 0xffff) as u16 as i16 as i32
}
fn hiword(l: LPARAM) -> i32 {
    ((l.0 >> 16) & 0xffff) as u16 as i16 as i32
}

/// Posición del cursor en pantalla.
fn cursor() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

fn contains(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Pulsa Win (+ tecla): Inicio, búsqueda (S), ajustes rápidos (A), notificaciones y calendario (N).
fn send_win(key: Option<VIRTUAL_KEY>) {
    let k = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let mut inputs = vec![k(VK_LWIN, false)];
    if let Some(c) = key {
        inputs.push(k(c, false));
        inputs.push(k(c, true));
    }
    inputs.push(k(VK_LWIN, true));
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn vk(c: u8) -> VIRTUAL_KEY {
    VIRTUAL_KEY(c as u16)
}

/// Fondo del dock. Lo compone Windows (DWM): ni capturas de pantalla ni GPU propia.
fn apply_backdrop(hwnd: HWND, backdrop: Backdrop, light: bool) {
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient: u32,
        animation: u32,
    }
    #[repr(C)]
    struct CompositionData {
        attribute: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    type SetWca = unsafe extern "system" fn(HWND, *mut CompositionData) -> i32;
    unsafe {
        let dark: i32 = if light { 0 } else { 1 };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
        // El desenfoque ignora la región de la ventana: ahí las esquinas las redondea DWM (sin su borde, que
        // ya lo dibuja el dock).
        let corner = if backdrop == Backdrop::None { DWMWCP_DONOTROUND } else { DWMWCP_ROUND };
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        let no_border: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &no_border as *const _ as _, 4);
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else { return };
        let Some(proc_) = GetProcAddress(user32, PCSTR(b"SetWindowCompositionAttribute\0".as_ptr())) else { return };
        let set: SetWca = std::mem::transmute(proc_);
        // 0 = sin efecto, 4 = acrílico (color AABBGGRR). El desenfoque clásico (3) sale negro en Windows 11
        // reciente, así que "desenfoque" es acrílico con un tinte casi nulo y "esmerilado" uno claro y lechoso.
        let (state, gradient) = match backdrop {
            Backdrop::None => (0, 0),
            Backdrop::Blur => (4, if light { 0x10_f4_f4_f4 } else { 0x08_10_0e_0e }),
            Backdrop::Acrylic => (4, if light { 0x48_f6_f6_f6 } else { 0x30_4a_44_42 }),
        };
        let mut accent = AccentPolicy { state, flags: 0, gradient, animation: 0 };
        let mut data = CompositionData {
            attribute: 19, // WCA_ACCENT_POLICY
            data: &mut accent as *mut _ as _,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        set(hwnd, &mut data);
        // Va después del efecto: al quitar el desenfoque, Windows pierde la transparencia y el dock queda negro.
        let margins = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

/// Menús contextuales claros u oscuros según el tema del dock (uxtheme, ordinales 133/135/136, sin documentar
/// pero estables desde Windows 10 1903; los usan Notepad++ y otros).
fn theme_menus(hwnd: HWND, light: bool) {
    unsafe {
        let Ok(ux) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(p) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(p);
            set_mode(if light { 3 } else { 2 }); // ForceLight / ForceDark
        }
        if let Some(p) = GetProcAddress(ux, PCSTR(133 as *const u8)) {
            let allow: unsafe extern "system" fn(HWND, windows::core::BOOL) -> windows::core::BOOL = std::mem::transmute(p);
            let _ = allow(hwnd, (!light).into());
        }
        if let Some(p) = GetProcAddress(ux, PCSTR(136 as *const u8)) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(p);
            flush();
        }
    }
}

unsafe extern "system" fn on_win_event(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object == 0 {
        taskbar::on_window_shown(hwnd);
        notify::ensure_on_top();
    }
}

fn open_url(url: &str) {
    let wurl = apps::wide(url);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wurl.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

impl Dock {
    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn s(&self, v: f32) -> f32 {
        v * self.scale
    }

    // ------------------------------------------------------------------------------------ configuración

    fn widgets(&self) -> Vec<W> {
        self.cfg.widgets.iter().filter_map(|w| W::parse(w)).collect()
    }

    /// Lleva el tema a Windows (si está activado). "Tono del sistema" devuelve los colores propios del usuario.
    fn push_system_colors(&self) {
        if !self.cfg.system_colors {
            return;
        }
        if self.cfg.theme == "system" {
            crate::syscolor::restore();
            return;
        }
        // Los temas de color (Cobalto, Púrpura…) tiñen también Inicio; los de vidrio y los neutros usan el acento.
        let colored = matches!(self.cfg.theme.as_str(), "cobalt" | "purple" | "teal" | "rose" | "bright-pink" | "orange" | "cerulean");
        let accent = match self.cfg.theme.as_str() {
            // El rosa pastel no se lee como acento sobre blanco: Windows usa un rosa más intenso.
            "pastel-pink" => crate::gfx::rgba(0xa83a62, 1.0),
            _ if colored => self.theme.surface,
            _ => self.accent,
        };
        crate::syscolor::apply(self.theme.light, accent, colored);
    }

    fn apply_config(&mut self) {
        self.theme = config::theme_for(&self.cfg);
        // Con los efectos de transparencia de Windows apagados, el desenfoque sale negro: se usa vidrio ahumado
        // semitransparente (sin desenfoque) hasta que se vuelvan a activar.
        if self.theme.backdrop != Backdrop::None && !sys::transparency_enabled() {
            self.theme.backdrop = Backdrop::None;
            let a = if self.cfg.glass == "frost" { 0.78 } else { 0.62 };
            self.theme.surface = Color { a: self.theme.surface.a.max(a), ..self.theme.surface };
        }
        self.size = config::size(&self.cfg.size);
        self.accent = self.cfg.accent_color();
        self.fonts = None;
        apply_backdrop(self.hwnd, self.theme.backdrop, self.theme.light);
        // Al cambiar de modo hay que volver a poner o quitar el recorte.
        self.region = (0, 0);
        theme_menus(self.hwnd, self.theme.light);
        self.start_bmp = if self.cfg.start_image.is_empty() {
            None
        } else {
            self.gfx.bitmap_from_file(&self.cfg.start_image, 128)
        };
        let ws = self.widgets();
        if ws.contains(&W::Volume) || ws.contains(&W::System) {
            if self.volume.is_none() {
                self.volume = Volume::new();
            }
        } else {
            self.volume = None;
        }
        if ws.contains(&W::System) {
            if self.netwatch.is_none() {
                self.netwatch = NetWatch::new();
            }
            self.refresh_system();
        } else {
            self.netwatch = None;
        }
        self.tray_structure = u64::MAX; // vuelve a calcular qué íconos van junto al reloj
        self.sync_tray();
        unsafe {
            if ws.contains(&W::Cpu) || ws.contains(&W::Ram) {
                self.cpu.sample();
                self.ram = sys::ram_percent();
                SetTimer(Some(self.hwnd), TIMER_SYS, 2000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_SYS);
            }
        }
        if ws.contains(&W::Language) {
            self.lang = sys::keyboard_language(apps::foreground());
        }
        if self.cfg.calendar_ics != self.calendar_url {
            self.calendar_url = self.cfg.calendar_ics.clone();
            widgets::calendar_url(&self.calendar_url);
        }
        self.place();
    }

    fn save_and_apply(&mut self) {
        self.cfg.save();
        self.apply_config();
    }

    // ------------------------------------------------------------------------------------ ventana

    fn appbar_data(&self) -> APPBARDATA {
        APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: self.hwnd,
            uCallbackMessage: WM_APPBAR,
            ..Default::default()
        }
    }

    fn appbar_register(&self) {
        let mut abd = self.appbar_data();
        unsafe {
            SHAppBarMessage(ABM_NEW, &mut abd);
        }
        taskbar::set_appbar(self.hwnd);
    }

    fn appbar_remove(&self) {
        let mut abd = self.appbar_data();
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        taskbar::set_appbar(HWND::default());
    }

    /// Ancho que necesita el contenido (modo centrado), en píxeles.
    fn content_width(&self) -> f32 {
        let sz = self.size;
        let s = self.scale;
        let ph = (sz.height - 2.0 * sz.padding) * s;
        let gap = sz.gap * s;
        let ws = self.widgets();
        let mut wleft = ph + gap + self.apps.len() as f32 * ph;
        let left: Vec<W> = ws.iter().copied().filter(|w| w.wide()).collect();
        let right: Vec<W> = ws.iter().copied().filter(|w| !w.wide()).collect();
        if !left.is_empty() {
            wleft += 2.0 * gap + 1.0;
            wleft += left.iter().map(|&w| self.widget_width(w)).sum::<f32>() + gap * (left.len() as f32 - 1.0);
        }
        let wright: f32 = right.iter().map(|&w| self.widget_width(w)).sum::<f32>() + gap * (right.len().max(1) as f32 - 1.0);
        wleft + if right.is_empty() { 0.0 } else { 3.0 * gap + wright } + 2.0 * sz.padding * 2.0 * s
    }

    fn tray_chevron_w(&self) -> f32 {
        (self.size.height - 2.0 * self.size.padding) * self.scale * 0.72
    }

    fn tray_cell_w(&self) -> f32 {
        (self.size.height - 2.0 * self.size.padding) * self.scale * 0.66
    }

    fn widget_width(&self, w: W) -> f32 {
        let sz = self.size;
        let s = self.scale;
        match w {
            W::Search | W::Media | W::Claude | W::Calendar => (2.0 * sz.unit + sz.gap) * s,
            // ^ + los íconos que van junto al reloj
            W::Tray => self.tray_chevron_w() + self.tray_inline.len() as f32 * self.tray_cell_w() + if self.tray_inline.is_empty() { 0.0 } else { 4.0 * s },
            // red + volumen (+ batería)
            W::System => (if self.battery.is_some() { 3.0 } else { 2.0 }) * 24.0 * s + 16.0 * s,
            W::Volume | W::Language => sz.unit * 0.82 * s,
            W::Cpu | W::Ram | W::Clock => sz.unit * s,
        }
    }

    /// Reserva la franja inferior (las ventanas maximizadas no quedan debajo) y coloca la ventana.
    fn place(&mut self) {
        if self.paused {
            return;
        }
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if !GetMonitorInfoW(monitor, &mut info).as_bool() {
                return;
            }
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            let scale = dx as f32 / 96.0;
            if self.fonts.is_none() || (scale - self.scale).abs() > 0.01 {
                self.scale = scale;
                self.fonts = self.gfx.fonts(scale, &self.size).ok();
            }
            let m = info.rcMonitor;
            let h = (self.size.height * scale).round() as i32;
            let margin = (MARGIN * scale).round() as i32;
            // Sin margen arriba: las ventanas maximizadas llegan hasta la cápsula y no asoma el fondo entre ambas.
            let thickness = h + margin;

            let mut abd = self.appbar_data();
            abd.uEdge = ABE_BOTTOM;
            abd.rc = RECT { top: m.bottom - thickness, ..m };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            let allowed = abd.rc;
            abd.rc = RECT { top: (m.bottom - thickness).min(allowed.bottom - thickness), ..allowed };
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let band = abd.rc;

            let full = (m.right - m.left) - 2 * margin;
            self.w = if self.cfg.full_width { full } else { (self.content_width().ceil() as i32).min(full) };
            self.h = h;
            self.x = m.left + ((m.right - m.left) - self.w) / 2;
            self.y = band.bottom - margin - h;
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), self.x, self.y, self.w, self.h, SWP_NOACTIVATE);
            // Cápsula sin desenfoque: las esquinas se recortan con una región. Con desenfoque no puede haber región,
            // porque anula el redondeado de DWM.
            if self.region != (self.w, self.h) {
                let rgn = (self.theme.backdrop == Backdrop::None).then(|| {
                    let r = (self.size.radius * scale * 2.0).round() as i32;
                    CreateRoundRectRgn(0, 0, self.w + 1, self.h + 1, r, r)
                });
                SetWindowRgn(self.hwnd, rgn, true);
                self.region = (self.w, self.h);
            }
        }
        self.layout();
        self.invalidate();
    }

    fn hook_taskbar(&mut self) {
        unsafe {
            if let Some(old) = self.hook.take() {
                let _ = UnhookWinEvent(old);
            }
            let Some(&tray) = taskbar::taskbars().first() else { return };
            let mut pid = 0u32;
            GetWindowThreadProcessId(tray, Some(&mut pid));
            let hook = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_win_event), pid, 0, WINEVENT_OUTOFCONTEXT);
            if !hook.is_invalid() {
                self.hook = Some(hook);
            }
        }
    }

    // ------------------------------------------------------------------------------------ apps

    fn refresh_apps(&mut self) {
        let pinned = apps::read_pinned(&mut self.lnk_cache);
        let mut wins = apps::task_windows(self.hwnd, &mut self.exe_cache);
        let old: HashMap<String, Vec<HWND>> = self.apps.drain(..).map(|a| (a.key, a.windows)).collect();

        // Accesos anclados sin un .exe detrás (el Explorador, apps de la Store): Windows agrupa por AppID, así que
        // las ventanas que no coinciden por ejecutable se comparan por AppID (con caché: se calcula una vez).
        let by_id: Vec<(String, String)> = pinned
            .iter()
            .filter(|p| p.target.is_none())
            .filter_map(|p| {
                let id = match &p.app_id {
                    Some(id) => id.clone(),
                    None => self
                        .lnk_ids
                        .entry(p.lnk.clone())
                        .or_insert_with(|| jumplist::app_id(Some(&p.lnk.to_string_lossy()), None))
                        .clone()?,
                };
                Some((p.lnk.to_string_lossy().to_lowercase(), id))
            })
            .collect();
        if !by_id.is_empty() {
            let exes: HashSet<String> = pinned.iter().filter_map(|p| p.target.clone()).collect();
            for (h, exe) in &mut wins {
                if exes.contains(exe.as_str()) {
                    continue;
                }
                let id = self.win_ids.entry(h.0 as isize).or_insert_with(|| jumplist::app_id(None, Some(*h)));
                if let Some((key, _)) = by_id.iter().find(|(_, pid)| Some(pid) == id.as_ref()) {
                    *exe = key.clone();
                }
            }
            self.win_ids.retain(|k, _| wins.iter().any(|(h, _)| h.0 as isize == *k));
        }

        let mut list: Vec<App> = Vec::new();
        for p in pinned {
            let lnk = p.lnk.to_string_lossy().into_owned();
            let key = p.target.unwrap_or_else(|| lnk.to_lowercase());
            if list.iter().any(|a| a.key == key) {
                continue;
            }
            list.push(App { key, path: lnk, name: p.name, windows: Vec::new() });
        }
        for (_, exe) in &wins {
            if !list.iter().any(|a| &a.key == exe) && !self.order.contains(exe) {
                self.order.push(exe.clone());
            }
        }
        self.order.retain(|k| wins.iter().any(|(_, e)| e == k));
        for key in &self.order {
            if !list.iter().any(|a| &a.key == key) {
                // El nombre que muestra Windows (por AppID); si no hay, el del ejecutable. Se calcula una vez.
                let window = wins.iter().find(|(_, e)| e == key).map(|(h, _)| *h);
                let name = self
                    .names
                    .entry(key.clone())
                    .or_insert_with(|| {
                        jumplist::app_id(None, window).and_then(|id| jumplist::display_name(&id)).unwrap_or_else(|| {
                            let stem = std::path::Path::new(key).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                            let mut name: Vec<char> = stem.chars().collect();
                            if let Some(c) = name.first_mut() {
                                *c = c.to_ascii_uppercase();
                            }
                            name.into_iter().collect()
                        })
                    })
                    .clone();
                list.push(App { key: key.clone(), path: key.clone(), name, windows: Vec::new() });
            }
        }
        for app in &mut list {
            let current: Vec<HWND> = wins.iter().filter(|(_, e)| *e == app.key).map(|(h, _)| *h).collect();
            let mut ordered: Vec<HWND> =
                old.get(&app.key).map(|v| v.iter().copied().filter(|h| current.contains(h)).collect()).unwrap_or_default();
            for h in current {
                if !ordered.contains(&h) {
                    ordered.push(h);
                }
            }
            app.windows = ordered;
        }
        for app in &list {
            if self.icons.contains_key(&app.path) {
                continue;
            }
            let icon = apps::file_icon(&app.path).or_else(|| app.windows.first().and_then(|&h| apps::window_icon(h)));
            let bmp = icon.and_then(|i| {
                let b = self.gfx.bitmap_from_icon(i).ok();
                unsafe {
                    let _ = DestroyIcon(i);
                }
                b
            });
            self.icons.insert(app.path.clone(), bmp);
        }
        let changed_count = self.apps.len() != list.len();
        self.apps = list;
        if changed_count && !self.cfg.full_width {
            self.place();
        } else {
            self.layout();
            self.invalidate();
        }
        self.preview_sync();
    }

    fn schedule_refresh(&self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_REFRESH, 150, None);
        }
    }

    fn schedule_clock(&self) {
        let now = unsafe { GetLocalTime() };
        let ms = (60 - now.wSecond as u32) * 1000 - now.wMilliseconds as u32 + 50;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_CLOCK, ms, None);
        }
    }

    // ------------------------------------------------------------------------------------ datos de widgets

    fn pull_data(&mut self) {
        self.media = widgets::media();
        let art_id = self.media.art_id;
        if self.art.as_ref().map(|a| a.0) != Some(art_id) {
            let (big, tiny) = match &self.media.art {
                Some(a) => (
                    self.gfx.bitmap_from_pixels(a[0].0, a[0].1, &a[0].2).ok(),
                    self.gfx.bitmap_from_pixels(a[1].0, a[1].1, &a[1].2).ok(),
                ),
                None => (None, None),
            };
            self.art = Some((art_id, big, tiny));
        }
        self.claude = widgets::claude();
        self.event = widgets::next_event();
        self.invalidate();
    }

    // ------------------------------------------------------------------------------------ layout

    fn layout(&mut self) {
        let sz = self.size;
        let s = self.scale;
        let w = self.w as f32;
        let h = self.h as f32;
        let pad = sz.padding * s;
        let padx = sz.padding * 2.0 * s;
        let gap = sz.gap * s;
        let (top, bottom) = (pad, h - pad);
        let ph = bottom - top;
        let ws = self.widgets();
        let mut left: Vec<W> = ws.iter().copied().filter(|w| w.wide()).collect();
        let right: Vec<W> = ws.iter().copied().filter(|w| !w.wide()).collect();
        let mut hits = Vec::new();

        // Derecha: widgets chicos, alineados al borde.
        let mut rx = w - padx;
        for &wd in right.iter().rev() {
            let ww = self.widget_width(wd);
            let r = rect(rx - ww, top, rx, bottom);
            if wd == W::Tray {
                // Los íconos van a la derecha del ^ (se registran antes para ganar el clic).
                let cw = self.tray_cell_w();
                let mut ix = r.left + self.tray_chevron_w();
                for &id in &self.tray_inline {
                    hits.push(Hit { rect: rect(ix, top, ix + cw, bottom), action: Action::TrayIcon(id) });
                    ix += cw;
                }
            }
            hits.push(Hit { rect: r, action: Action::Widget(wd) });
            rx -= ww + gap;
        }
        let limit = if right.is_empty() { w - padx } else { rx - 2.0 * gap };

        // Inicio + apps: centrados en la barra (como Windows 11) o a la izquierda. Las tarjetas anchas van a la
        // izquierda. Si no entra todo, primero se achican las apps y después se quitan tarjetas desde el final.
        let center = self.cfg.center_apps;
        let cards_w = |list: &[W]| -> f32 {
            if list.is_empty() {
                0.0
            } else {
                list.iter().map(|&wd| self.widget_width(wd)).sum::<f32>() + gap * (list.len() as f32 - 1.0) + 2.0 * gap + 1.0
            }
        };
        let n = self.apps.len();
        let mut cell = ph;
        let avail_for = |list: &[W]| limit - padx - (ph + gap) - cards_w(list);
        loop {
            let avail = avail_for(&left);
            if n as f32 * cell <= avail {
                break;
            }
            if cell > ph * 0.78 {
                cell = (avail / n.max(1) as f32).max(ph * 0.78);
                continue;
            }
            if left.pop().is_some() {
                continue;
            }
            break;
        }
        let fit = ((avail_for(&left) / cell).floor().max(0.0) as usize).min(n);
        let group_w = ph + gap + fit as f32 * cell;

        let push_card = |hits: &mut Vec<Hit>, wd: W, x: f32| -> f32 {
            let ww = self.widget_width(wd);
            let r = rect(x, top, x + ww, bottom);
            if wd == W::Media {
                // Botones de reproducir/pausar y siguiente dentro de la tarjeta (se registran antes para ganar el clic).
                let d = ph - 12.0 * s;
                let next = rect(r.right - 8.0 * s - d * 0.8, r.top, r.right - 6.0 * s, r.bottom);
                let play = rect(next.left - d - 2.0 * s, r.top + 6.0 * s, next.left - 2.0 * s, r.bottom - 6.0 * s);
                hits.push(Hit { rect: play, action: Action::MediaToggle });
                hits.push(Hit { rect: next, action: Action::MediaNext });
            }
            hits.push(Hit { rect: r, action: Action::Widget(wd) });
            ww
        };

        let mut sep_x = None;
        let mut x;
        if center {
            // Tarjetas desde el borde izquierdo; el grupo de apps centrado pero sin pisarlas.
            x = padx;
            for &wd in &left {
                x += push_card(&mut hits, wd, x) + gap;
            }
            let min_x = if left.is_empty() { padx } else { x + gap };
            x = ((w - group_w) / 2.0).max(min_x).min((limit - group_w).max(min_x)).round();
        } else {
            x = padx;
        }
        hits.push(Hit { rect: rect(x, top, x + ph, bottom), action: Action::Start });
        x += ph + gap;
        for i in 0..fit {
            hits.push(Hit { rect: rect(x, top, x + cell, bottom), action: Action::App(i) });
            x += cell;
        }
        if !center && !left.is_empty() {
            sep_x = Some(x + gap);
            x += 2.0 * gap + 1.0;
            for &wd in &left {
                x += push_card(&mut hits, wd, x) + gap;
            }
        }
        self.sep_x = sep_x;
        self.hits = hits;
        self.publish_tray_rects();
    }

    // ------------------------------------------------------------------------------------ bandeja (host)

    fn screen_rect(&self, r: D2D_RECT_F) -> RECT {
        RECT {
            left: self.x + r.left as i32,
            top: self.y + r.top as i32,
            right: self.x + r.right as i32,
            bottom: self.y + r.bottom as i32,
        }
    }

    /// Cada app sabe dónde está su ícono (para abrir su ventana emergente al lado), como con la barra original.
    fn publish_tray_rects(&self) {
        let mut rects: Vec<(u64, RECT)> = self
            .hits
            .iter()
            .filter_map(|h| match h.action {
                Action::TrayIcon(id) => Some((id, self.screen_rect(h.rect))),
                _ => None,
            })
            .collect();
        if self.tray.open {
            for (i, &id) in self.tray.items.iter().enumerate() {
                let c = self.tray_cell(i);
                rects.push((
                    id,
                    RECT {
                        left: self.tray.x + c.left as i32,
                        top: self.tray.y + c.top as i32,
                        right: self.tray.x + c.right as i32,
                        bottom: self.tray.y + c.bottom as i32,
                    },
                ));
            }
        }
        let chevron = self.rect_of(Action::Widget(W::Tray)).map(|r| self.screen_rect(r)).unwrap_or_default();
        notify::set_rects(&rects, chevron);
    }

    /// Un ícono va junto al reloj si Windows lo tiene "mostrado" (Configuración > Barra de tareas) o si el usuario
    /// lo eligió en el menú del dock.
    fn tray_is_inline(&self, exe: &str) -> bool {
        if self.cfg.tray_hide.iter().any(|e| e == exe) {
            return false;
        }
        self.cfg.tray_show.iter().any(|e| e == exe) || self.tray_promoted.contains(exe)
    }

    /// Se llama cuando una app cambia su ícono. Solo redibuja si cambió algo visible.
    fn sync_tray(&mut self) {
        notify::ack();
        notify::prune();
        let structure = notify::structure_gen();
        if structure != self.tray_structure {
            self.tray_structure = structure;
            self.tray_promoted = tray::promoted();
        }
        if !self.cfg.has("tray") {
            if !self.tray_inline.is_empty() {
                self.tray_inline.clear();
                self.layout();
                self.invalidate();
            }
            return;
        }
        let (inline, overflow, live): (Vec<u64>, Vec<u64>, Vec<u64>) = notify::with_icons(|icons| {
            let visible: Vec<&notify::TrayIcon> = icons.iter().filter(|i| !i.hidden && !i.icon.is_invalid()).collect();
            let inline = visible.iter().filter(|i| self.tray_is_inline(&i.exe)).map(|i| i.id).collect();
            let overflow = visible.iter().filter(|i| !self.tray_is_inline(&i.exe)).map(|i| i.id).collect();
            (inline, overflow, icons.iter().map(|i| i.id).collect())
        })
        .unwrap_or_default();
        self.tray_bmps.retain(|id, _| live.contains(id));

        // Solo se convierten a imagen los íconos que se ven.
        let mut needed = inline.clone();
        if self.tray.open {
            needed.extend(overflow.iter().copied());
        }
        let sig: Vec<(u64, u64)> = notify::with_icons(|icons| {
            needed
                .iter()
                .filter_map(|id| icons.iter().find(|i| i.id == *id).map(|i| (i.id, i.icon_gen)))
                .collect()
        })
        .unwrap_or_default();
        for &(id, gen) in &sig {
            if self.tray_bmps.get(&id).map(|b| b.0) == Some(gen) {
                continue;
            }
            let icon = notify::with_icons(|icons| icons.iter().find(|i| i.id == id).map(|i| i.icon)).flatten();
            let bmp = icon.and_then(|h| self.gfx.bitmap_from_icon(h).ok());
            self.tray_bmps.insert(id, (gen, bmp));
        }

        let layout_changed = inline != self.tray_inline;
        self.tray_inline = inline;
        if layout_changed {
            if self.cfg.full_width {
                self.layout();
            } else {
                self.place();
            }
            self.invalidate();
        } else if sig != self.tray_sig {
            self.invalidate();
        }
        self.tray_sig = sig;
        if self.tray.open && self.tray.items != overflow {
            self.tray.items = overflow;
            self.size_tray_panel();
            self.render_tray();
            self.publish_tray_rects();
        } else if self.tray.open {
            self.render_tray();
        }
    }

    fn tray_tip(&self, id: u64) -> Option<(String, bool)> {
        notify::with_icons(|icons| icons.iter().find(|i| i.id == id).map(|i| (i.tip.clone(), i.wants_popup()))).flatten()
    }

    /// El mouse entra o sale de un ícono: las apps modernas muestran su propia ventana emergente (NIN_POPUPOPEN).
    fn tray_hover_changed(&mut self, id: Option<u64>) {
        if self.tray_popup == id {
            return;
        }
        let pt = cursor();
        if let Some(old) = self.tray_popup.take() {
            notify::send(old, notify::NIN_POPUPCLOSE, pt.x, pt.y);
        }
        if let Some(new) = id {
            notify::send(new, 0x0200 /* WM_MOUSEMOVE */, pt.x, pt.y);
            if self.tray_tip(new).is_some_and(|t| t.1) {
                notify::send(new, notify::NIN_POPUPOPEN, pt.x, pt.y);
                self.tray_popup = Some(new);
            }
        }
    }

    fn tray_mouse(&mut self, id: u64, msg: u32) {
        let pt = cursor();
        let now = unsafe { GetTickCount64() };
        match msg {
            WM_LBUTTONDOWN => {
                let double = self.tray_last_click.0 == id
                    && now.saturating_sub(self.tray_last_click.1) <= unsafe { GetDoubleClickTime() } as u64;
                if double {
                    self.tray_last_click = (0, 0);
                    notify::send(id, 0x0203 /* WM_LBUTTONDBLCLK */, pt.x, pt.y);
                } else {
                    self.tray_last_click = (id, now);
                    notify::send(id, WM_LBUTTONDOWN, pt.x, pt.y);
                }
            }
            WM_LBUTTONUP => notify::left_click(id, pt.x, pt.y, false),
            WM_RBUTTONDOWN => notify::send(id, WM_RBUTTONDOWN, pt.x, pt.y),
            WM_RBUTTONUP => notify::right_click(id, pt.x, pt.y),
            WM_MBUTTONUP => notify::send(id, WM_MBUTTONUP, pt.x, pt.y),
            _ => {}
        }
    }

    fn refresh_system(&mut self) {
        self.net = sys::network();
        let battery = sys::battery();
        let width_changed = battery.is_some() != self.battery.is_some();
        self.battery = battery;
        if width_changed {
            self.layout();
        }
        self.invalidate();
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<Action> {
        let media_live = self.media.has_session;
        self.hits
            .iter()
            .filter(|h| media_live || !matches!(h.action, Action::MediaToggle | Action::MediaNext))
            .find(|h| contains(&h.rect, x as f32, y as f32))
            .map(|h| h.action)
    }

    fn rect_of(&self, action: Action) -> Option<D2D_RECT_F> {
        self.hits.iter().find(|h| h.action == action).map(|h| h.rect)
    }

    // ------------------------------------------------------------------------------------ dibujo

    fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let rc = RECT { left: 0, top: 0, right: self.w, bottom: self.h };
            let params = BP_PAINTPARAMS {
                cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
                dwFlags: BPPF_ERASE,
                prcExclude: std::ptr::null_mut(),
                pBlendFunction: std::ptr::null_mut(),
            };
            let mut mem = HDC::default();
            let buffer = BeginBufferedPaint(hdc, &rc, BPBF_TOPDOWNDIB, Some(&params), &mut mem);
            if buffer != 0 {
                if self.gfx.bind(mem, &rc).is_ok() {
                    self.gfx.rt.BeginDraw();
                    self.gfx.rt.Clear(Some(&rgba(0, 0.0)));
                    self.draw();
                    if self.gfx.rt.EndDraw(None, None).is_err() {
                        let _ = self.gfx.reset();
                        self.icons.clear();
                        self.art = None;
                        self.start_bmp = None;
                    }
                }
                let _ = EndBufferedPaint(buffer, true);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn card(&self, r: D2D_RECT_F, hovered: bool) {
        let t = &self.theme;
        let radius = self.s(self.size.card_radius);
        let fill = if hovered { t.card_hover } else { t.card };
        if self.cfg.theme == "transparent" && !hovered {
            self.gfx.stroke_round(inset(r, 0.5), radius, t.card_border, 1.0);
            return;
        }
        self.gfx.fill_round(r, radius, fill);
        self.gfx.stroke_round(inset(r, 0.5), radius, t.card_border, 1.0);
    }

    /// Cuadrado redondeado de la izquierda de cada tarjeta (ícono de la música, Claude, fecha).
    fn tile(&self, r: D2D_RECT_F) -> D2D_RECT_F {
        let p = self.s(5.0);
        let side = (r.bottom - r.top) - 2.0 * p;
        rect(r.left + p, r.top + p, r.left + p + side, r.top + p + side)
    }

    fn draw(&self) {
        let Some(f) = self.fonts.as_ref() else { return };
        let g = &self.gfx;
        let t = &self.theme;
        let (w, h) = (self.w as f32, self.h as f32);
        // Con desenfoque, el radio es el de las esquinas de DWM (8 px lógicos).
        let radius = self.s(if t.backdrop == Backdrop::None { self.size.radius } else { 8.0 });

        // Cápsula de vidrio.
        g.glass(rect(0.0, 0.0, w, h), radius, t.surface, t.border, t.sheen);

        if let Some(sx) = self.sep_x {
            let sx = sx.floor();
            g.fill_rect(rect(sx, h * 0.28, sx + 1.0, h * 0.72), with_alpha(t.text, 0.14));
        }

        for hit in &self.hits {
            let r = hit.rect;
            let hovered = self.hover == Some(hit.action);
            let pressed = hovered && self.pressed == Some(hit.action);
            match hit.action {
                Action::Start => self.draw_start(r, hovered, pressed),
                Action::App(i) => self.draw_app(i, r, hovered, pressed, f),
                Action::Widget(wd) => {
                    let card_hover = hovered
                        || (wd == W::Media
                            && matches!(self.hover, Some(Action::MediaToggle) | Some(Action::MediaNext)));
                    match wd {
                        W::Media => self.draw_media(r, card_hover, f),
                        W::Claude => self.draw_claude(r, hovered, f),
                        W::Calendar => self.draw_calendar(r, hovered, f),
                        W::Search => {
                            self.card(r, hovered);
                            g.text("\u{E721}", &f.icon, rect(r.left + self.s(6.0), r.top, r.left + self.s(32.0), r.bottom), t.muted);
                            g.text("Buscar o abrir", &f.sub, rect(r.left + self.s(34.0), r.top, r.right - self.s(8.0), r.bottom), t.faint);
                        }
                        W::Clock => {
                            self.card(r, hovered);
                            let now = unsafe { GetLocalTime() };
                            let time = if self.cfg.clock_24h {
                                format!("{:02}:{:02}", now.wHour, now.wMinute)
                            } else {
                                let h12 = match now.wHour % 12 {
                                    0 => 12,
                                    x => x,
                                };
                                format!("{}:{:02} {}", h12, now.wMinute, if now.wHour < 12 { "a. m." } else { "p. m." })
                            };
                            let date = format!("{:02}/{:02}/{}", now.wDay, now.wMonth, now.wYear);
                            let cy = (r.top + r.bottom) / 2.0;
                            g.text(&time, &f.bold_center, rect(r.left, r.top + self.s(2.0), r.right, cy + self.s(1.0)), t.text);
                            g.text(&date, &f.small_center, rect(r.left, cy - self.s(1.0), r.right, r.bottom - self.s(3.0)), t.muted);
                        }
                        W::Tray => self.draw_tray(r, hovered, f),
                        W::System => self.draw_system(r, hovered, f),
                        W::Cpu | W::Ram => {
                            self.card(r, hovered);
                            let pct = if wd == W::Cpu { self.cpu.percent } else { self.ram };
                            let label = if wd == W::Cpu { "CPU" } else { "RAM" };
                            let ic = rect(r.left + self.s(10.0), 0.0, r.left + self.s(26.0), 0.0);
                            let cy = (r.top + r.bottom) / 2.0;
                            self.draw_chip(ic.left, cy, self.s(15.0), wd == W::Ram);
                            let tx = rect(ic.right + self.s(6.0), r.top, r.right - self.s(4.0), r.bottom);
                            g.text(&format!("{:.0} %", pct), &f.title, rect(tx.left, r.top + self.s(3.0), tx.right, cy + self.s(1.0)), t.text);
                            g.text(label, &f.sub, rect(tx.left, cy - self.s(1.0), tx.right, r.bottom - self.s(3.0)), t.muted);
                        }
                        W::Volume => {
                            self.card(r, hovered);
                            let (level, muted) = self.volume.as_ref().map(|v| v.level()).unwrap_or((0.0, true));
                            let glyph = if muted {
                                "\u{E74F}"
                            } else if level < 1.0 {
                                "\u{E992}"
                            } else if level < 34.0 {
                                "\u{E993}"
                            } else if level < 67.0 {
                                "\u{E994}"
                            } else {
                                "\u{E995}"
                            };
                            let mid = r.left + (r.right - r.left) * 0.42;
                            g.text(glyph, &f.icon_small, rect(r.left + self.s(4.0), r.top, mid, r.bottom), t.text);
                            let label = if muted { "Mudo".to_string() } else { format!("{:.0}%", level) };
                            g.text(&label, &f.bold_center, rect(mid - self.s(6.0), r.top, r.right - self.s(4.0), r.bottom), t.text);
                        }
                        W::Language => {
                            self.card(r, hovered);
                            let mid = r.left + (r.right - r.left) * 0.4;
                            g.text("\u{E765}", &f.icon_small, rect(r.left + self.s(4.0), r.top, mid, r.bottom), t.muted);
                            g.text(&self.lang, &f.bold_center, rect(mid - self.s(4.0), r.top, r.right - self.s(4.0), r.bottom), t.text);
                        }
                    }
                }
                Action::MediaToggle | Action::MediaNext | Action::TrayIcon(_) => {}
            }
        }
    }

    /// `^` y, a su derecha, los íconos reales de las apps que van junto al reloj.
    fn draw_tray(&self, r: D2D_RECT_F, hovered: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        let on_icon = matches!(self.hover, Some(Action::TrayIcon(_)));
        self.card(r, false);
        let chev = rect(r.left, r.top, r.left + self.tray_chevron_w(), r.bottom);
        if (hovered && !on_icon) || self.tray.open {
            g.fill_round(inset(chev, self.s(3.0)), self.s(self.size.card_radius - 3.0).max(4.0), t.card_hover);
        }
        g.text(if self.tray.open { "\u{E70D}" } else { "\u{E70E}" }, &f.icon_small, chev, t.text);
        let side = self.s(16.0) * (self.size.icon / 30.0).clamp(0.85, 1.2);
        for hit in &self.hits {
            let Action::TrayIcon(id) = hit.action else { continue };
            let c = hit.rect;
            if self.hover == Some(hit.action) {
                let a = if self.pressed == Some(hit.action) { 0.16 } else { 0.1 };
                g.fill_round(inset(c, self.s(3.0)), self.s(6.0), with_alpha(t.text, a));
            }
            let (cx, cy) = ((c.left + c.right) / 2.0, (c.top + c.bottom) / 2.0);
            if let Some(Some(bmp)) = self.tray_bmps.get(&id).map(|b| &b.1) {
                g.bitmap(bmp, rect(cx - side / 2.0, cy - side / 2.0, cx + side / 2.0, cy + side / 2.0), 1.0);
            }
        }
    }

    /// Red, volumen y batería, como el botón de configuración rápida de Windows 11.
    fn draw_system(&self, r: D2D_RECT_F, hovered: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        self.card(r, hovered);
        let cell = self.s(24.0);
        let mut x = r.left + self.s(8.0);
        let mut slot = |glyph: &str, back: Option<&str>, color: Color| {
            let c = rect(x, r.top, x + cell, r.bottom);
            if let Some(b) = back {
                g.text(b, &f.icon_small, c, with_alpha(t.text, 0.28));
            }
            g.text(glyph, &f.icon_small, c, color);
            x += cell;
        };
        // Red: barras del Wi-Fi sobre el abanico tenue, como Windows.
        match self.net {
            sys::Net::Wifi(bars, internet) => {
                let glyph = match bars {
                    1 => "\u{E872}",
                    2 => "\u{E873}",
                    3 => "\u{E874}",
                    _ => "\u{E701}",
                };
                if internet {
                    slot(glyph, Some("\u{E701}"), t.text);
                } else {
                    slot("\u{EB62}", None, t.text);
                }
            }
            sys::Net::Ethernet(true) => slot("\u{E839}", None, t.text),
            sys::Net::Ethernet(false) => slot("\u{EB55}", None, t.text),
            sys::Net::Offline => slot("\u{F384}", None, t.text),
            sys::Net::Unknown => slot("\u{E774}", None, t.muted),
        }
        let (level, muted) = self.volume.as_ref().map(|v| v.level()).unwrap_or((0.0, true));
        let vol = if muted {
            "\u{E74F}"
        } else if level < 1.0 {
            "\u{E992}"
        } else if level < 34.0 {
            "\u{E993}"
        } else if level < 67.0 {
            "\u{E994}"
        } else {
            "\u{E995}"
        };
        slot(vol, None, t.text);
        if let Some((pct, charging)) = self.battery {
            let step = ((pct as u32 + 5) / 10).min(10);
            let glyph = match (charging, step) {
                (false, 10) => '\u{E83F}',
                (false, s) => char::from_u32(0xE850 + s).unwrap_or('\u{E850}'),
                (true, 10) => '\u{EA93}',
                (true, s) => char::from_u32(0xE85A + s).unwrap_or('\u{E85A}'),
            };
            let color = if pct <= 10 && !charging { rgba(RED, 1.0) } else { t.text };
            slot(&glyph.to_string(), None, color);
        }
    }

    fn draw_start(&self, r: D2D_RECT_F, hovered: bool, pressed: bool) {
        let g = &self.gfx;
        let t = &self.theme;
        self.card(r, hovered || pressed);
        if let Some(bmp) = &self.start_bmp {
            let size = unsafe { bmp.GetSize() };
            let box_ = inset(r, self.s(5.0));
            let bw = box_.right - box_.left;
            let bh = box_.bottom - box_.top;
            let k = (bw / size.width).min(bh / size.height);
            let (iw, ih) = (size.width * k, size.height * k);
            let cx = (r.left + r.right) / 2.0;
            let cy = (r.top + r.bottom) / 2.0;
            g.bitmap(bmp, rect(cx - iw / 2.0, cy - ih / 2.0, cx + iw / 2.0, cy + ih / 2.0), 1.0);
            return;
        }
        // Cuatro casillas redondeadas, como en el video.
        let side = (r.bottom - r.top) * 0.2;
        let gap = (r.bottom - r.top) * 0.07;
        let cx = (r.left + r.right) / 2.0;
        let cy = (r.top + r.bottom) / 2.0;
        let x0 = cx - side - gap / 2.0;
        let y0 = cy - side - gap / 2.0;
        for (i, j) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
            let x = x0 + i * (side + gap);
            let y = y0 + j * (side + gap);
            g.fill_round(rect(x, y, x + side, y + side), side * 0.28, with_alpha(t.text, if pressed { 0.7 } else { 0.95 }));
        }
    }

    fn draw_app(&self, i: usize, r: D2D_RECT_F, hovered: bool, pressed: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        let Some(app) = self.apps.get(i) else { return };
        if hovered {
            g.fill_round(inset(r, self.s(1.0)), self.s(self.size.card_radius), t.card_hover);
        }
        let mut size = self.s(self.size.icon).min(r.right - r.left - self.s(8.0));
        if hovered && !pressed {
            size *= 1.08;
        }
        let cx = (r.left + r.right) / 2.0;
        let cy = (r.top + r.bottom) / 2.0 - self.s(2.0);
        let icon_rect = rect(cx - size / 2.0, cy - size / 2.0, cx + size / 2.0, cy + size / 2.0);
        match self.icons.get(&app.path).and_then(|b| b.as_ref()) {
            Some(bmp) => g.bitmap(bmp, icon_rect, if pressed { 0.75 } else { 1.0 }),
            None => {
                g.fill_round(icon_rect, self.s(7.0), rgba(0x3a3a46, 1.0));
                let letter: String = app.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                g.text(&letter, &f.title, icon_rect, rgba(0xffffff, 0.9));
            }
        }
        if !app.windows.is_empty() {
            let active = app.windows.contains(&self.active);
            let y = r.bottom - self.s(2.5);
            if active {
                let iw = self.s(14.0);
                g.fill_round(rect(cx - iw / 2.0, y - self.s(1.5), cx + iw / 2.0, y + self.s(1.5)), self.s(1.5), self.accent);
            } else {
                g.fill_circle(cx, y, self.s(2.0), with_alpha(t.text, 0.5));
            }
        }
    }

    fn draw_media(&self, r: D2D_RECT_F, hovered: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        let m = &self.media;
        let radius = self.s(self.size.card_radius);
        let cy = (r.top + r.bottom) / 2.0;
        if !m.has_session {
            self.card(r, hovered);
            let tile = self.tile(r);
            g.fill_round(tile, self.s(10.0), with_alpha(t.text, 0.08));
            g.text("\u{EC4F}", &f.icon, tile, t.muted);
            let tx = rect(tile.right + self.s(10.0), r.top, r.right - self.s(8.0), r.bottom);
            g.text("Sin reproducción", &f.title, rect(tx.left, r.top + self.s(2.0), tx.right, cy + self.s(1.0)), t.text);
            g.text("Pon música en cualquier app", &f.sub, rect(tx.left, cy - self.s(1.0), tx.right, r.bottom - self.s(3.0)), t.muted);
            return;
        }
        // Fondo: la carátula muy reducida y estirada se ve desenfocada; encima un velo oscuro para el texto.
        let tiny = self.art.as_ref().and_then(|a| a.2.as_ref());
        let on_art = tiny.is_some();
        match tiny {
            Some(bmp) => {
                g.fill_round_bitmap(bmp, r, radius, 1.0);
                g.fill_round(r, radius, rgba(0x000000, if hovered { 0.28 } else { 0.38 }));
                g.stroke_round(inset(r, 0.5), radius, rgba(0xffffff, 0.16), 1.0);
            }
            None => self.card(r, hovered),
        }
        let ink = if on_art { rgba(0xffffff, 1.0) } else { t.text };
        let muted = if on_art { rgba(0xffffff, 0.72) } else { t.muted };

        let mut tx_left = r.left + self.s(12.0);
        if let Some(big) = self.art.as_ref().and_then(|a| a.1.as_ref()) {
            let tile = self.tile(r);
            g.fill_round_bitmap(big, tile, self.s(9.0), 1.0);
            tx_left = tile.right + self.s(9.0);
        }
        let play = self.rect_of(Action::MediaToggle).unwrap_or(r);
        let next = self.rect_of(Action::MediaNext).unwrap_or(r);
        let tx_right = play.left - self.s(6.0);

        g.text(&m.title, &f.title, rect(tx_left, r.top + self.s(2.0), tx_right, cy + self.s(1.0)), ink);
        // Artista + chip con el nombre de la app.
        let chip_w = if m.app.is_empty() { 0.0 } else { g.measure(&m.app, &f.tiny_center) + self.s(12.0) };
        let artist_w = g.measure(&m.artist, &f.sub);
        let room = (tx_right - tx_left - chip_w - self.s(6.0)).max(0.0);
        let aw = artist_w.min(room);
        g.text(&m.artist, &f.sub, rect(tx_left, cy - self.s(1.0), tx_left + aw, r.bottom - self.s(3.0)), muted);
        if chip_w > 0.0 && tx_left + aw + self.s(6.0) + chip_w <= tx_right {
            let cx0 = tx_left + aw + if aw > 0.0 { self.s(6.0) } else { 0.0 };
            let chip = rect(cx0, cy + self.s(2.0), cx0 + chip_w, cy + self.s(15.0));
            g.fill_round(chip, self.s(6.5), with_alpha(self.accent, 0.28));
            g.text(&m.app, &f.tiny_center, chip, with_alpha(ink, 0.95));
        }
        // Botón circular de acento y "siguiente".
        let pc = ((play.left + play.right) / 2.0, (play.top + play.bottom) / 2.0);
        let pr = (play.bottom - play.top).min(play.right - play.left) / 2.0;
        let boost = if self.hover == Some(Action::MediaToggle) { 1.06 } else { 1.0 };
        g.fill_circle(pc.0, pc.1, pr * boost, self.accent);
        if m.playing {
            // Pausa: dos barras sólidas.
            let (bw, bh) = (pr * 0.22, pr * 0.72);
            for dx in [-pr * 0.2, pr * 0.2] {
                let x = pc.0 + dx;
                g.fill_round(rect(x - bw / 2.0, pc.1 - bh / 2.0, x + bw / 2.0, pc.1 + bh / 2.0), bw * 0.35, rgba(0xffffff, 1.0));
            }
        } else {
            // Reproducir: triángulo sólido (PlaySolid).
            g.text("\u{F5B0}", &f.icon_small, rect(pc.0 - pr + pr * 0.1, pc.1 - pr, pc.0 + pr + pr * 0.1, pc.1 + pr), rgba(0xffffff, 1.0));
        }
        let next_ink = if self.hover == Some(Action::MediaNext) { ink } else { with_alpha(ink, 0.8) };
        g.text("\u{E893}", &f.icon_small, next, next_ink);
    }

    fn draw_claude(&self, r: D2D_RECT_F, hovered: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        self.card(r, hovered);
        let tile = self.tile(r);
        g.fill_round(tile, self.s(9.0), rgba(CLAUDE_ORANGE, 1.0));
        // Estrella de Claude: rayos desde el centro.
        let (cx, cy) = ((tile.left + tile.right) / 2.0, (tile.top + tile.bottom) / 2.0);
        let rr = (tile.right - tile.left) * 0.3;
        for k in 0..12 {
            let a = k as f32 * std::f32::consts::PI / 6.0 + 0.13;
            let len = if k % 2 == 0 { rr } else { rr * 0.78 };
            g.line(cx + a.cos() * rr * 0.16, cy + a.sin() * rr * 0.16, cx + a.cos() * len, cy + a.sin() * len, rgba(0xffffff, 0.97), self.s(1.7));
        }
        let x0 = tile.right + self.s(9.0);
        let right = r.right - self.s(10.0);
        let mid = (r.top + r.bottom) / 2.0;
        let c = &self.claude;
        if c.status != ClaudeStatus::Ok {
            let (title, sub) = match &c.status {
                ClaudeStatus::Loading => ("Claude", "Cargando uso…".to_string()),
                ClaudeStatus::NoLogin => ("Claude", "Inicia sesión en Claude Code".to_string()),
                ClaudeStatus::Expired => ("Claude", "Abre Claude Code para renovar".to_string()),
                ClaudeStatus::Error(e) => ("Claude", e.clone()),
                ClaudeStatus::Ok => ("", String::new()),
            };
            g.text(title, &f.title, rect(x0, r.top + self.s(2.0), right, mid + self.s(1.0)), t.text);
            g.text(&sub, &f.sub, rect(x0, mid - self.s(1.0), right, r.bottom - self.s(3.0)), t.muted);
            return;
        }
        let now = widgets::now_unix();
        let label_w = self.s(50.0);
        let pct_w = self.s(32.0);
        let reset_w = self.s(40.0);
        let rows = [
            ("Sesión", c.session_pct, c.session_reset, GREEN),
            ("Semanal", c.weekly_pct, c.weekly_reset, ORANGE),
        ];
        let row_h = (r.bottom - r.top - self.s(10.0)) / 2.0;
        for (k, (label, pct, reset, color)) in rows.iter().enumerate() {
            let top = r.top + self.s(5.0) + k as f32 * row_h;
            let row = rect(x0, top, right, top + row_h);
            let ry = (row.top + row.bottom) / 2.0;
            g.text(label, &f.sub, rect(row.left, row.top, row.left + label_w, row.bottom), t.muted);
            let bar_l = row.left + label_w;
            let bar_r = right - pct_w - reset_w;
            if bar_r > bar_l + self.s(10.0) {
                let bh = self.s(3.0);
                g.fill_round(rect(bar_l, ry - bh / 2.0, bar_r, ry + bh / 2.0), bh / 2.0, t.track);
                let fill = bar_l + (bar_r - bar_l) * (pct / 100.0).clamp(0.0, 1.0);
                if fill > bar_l {
                    g.fill_round(rect(bar_l, ry - bh / 2.0, fill.max(bar_l + bh), ry + bh / 2.0), bh / 2.0, rgba(*color, 1.0));
                }
            }
            let reset_text = reset.map(|t| widgets::short_duration(t - now)).unwrap_or_default();
            g.text(&reset_text, &f.small_right, rect(bar_r, row.top, right - pct_w, row.bottom), t.faint);
            g.text(&format!("{:.0}%", pct), &f.bold_right, rect(right - pct_w, row.top, right, row.bottom), t.text);
        }
    }

    fn draw_calendar(&self, r: D2D_RECT_F, hovered: bool, f: &Fonts) {
        let g = &self.gfx;
        let t = &self.theme;
        self.card(r, hovered);
        let now = unsafe { GetLocalTime() };
        let tile = self.tile(r);
        g.fill_round(tile, self.s(9.0), with_alpha(t.text, 0.08));
        let th = tile.bottom - tile.top;
        g.text(widgets::DAYS_SHORT[now.wDayOfWeek as usize % 7], &f.tiny_center, rect(tile.left, tile.top + th * 0.06, tile.right, tile.top + th * 0.36), rgba(RED, 1.0));
        g.text(&now.wDay.to_string(), &f.large_center, rect(tile.left, tile.top + th * 0.26, tile.right, tile.bottom - th * 0.02), t.text);

        let x0 = tile.right + self.s(10.0);
        let right = r.right - self.s(10.0);
        let mid = (r.top + r.bottom) / 2.0;
        let (title, sub, urgent) = match &self.event {
            Some(e) => {
                let local_now = widgets::now_unix() + widgets::local_offset();
                let hm = |secs: i64| format!("{:02}:{:02}", (secs % 86400) / 3600, (secs % 3600) / 60);
                let today = local_now.div_euclid(86400);
                let sub = if e.all_day {
                    if e.start.div_euclid(86400) <= today { "Todo el día".to_string() } else { "Mañana · todo el día".to_string() }
                } else if e.start <= local_now {
                    format!("Ahora · hasta {}", hm(e.end))
                } else if e.start.div_euclid(86400) == today {
                    format!("{} · en {}", hm(e.start), widgets::short_duration(e.start - local_now))
                } else {
                    format!("Mañana {}", hm(e.start))
                };
                let urgent = !e.all_day && e.start > local_now && e.start - local_now <= 15 * 60;
                (e.title.clone(), sub, urgent)
            }
            None => {
                let day = widgets::DAYS[now.wDayOfWeek as usize % 7];
                let sub = if self.cfg.calendar_ics.is_empty() {
                    format!("{} de {}", now.wDay, widgets::MONTHS[(now.wMonth as usize + 11) % 12])
                } else {
                    "Sin eventos próximos".to_string()
                };
                (day.to_string(), sub, false)
            }
        };
        g.text(&title, &f.title, rect(x0, r.top + self.s(2.0), right, mid + self.s(1.0)), t.text);
        if urgent {
            // "14:10 · en 5 min": la parte de la cuenta regresiva en rojo, como en el video.
            if let Some((a, b)) = sub.split_once(" · ") {
                let head = format!("{a} · ");
                let hw = g.measure(&head, &f.sub);
                g.text(&head, &f.sub, rect(x0, mid - self.s(1.0), right, r.bottom - self.s(3.0)), t.muted);
                g.text(b, &f.sub, rect(x0 + hw, mid - self.s(1.0), right, r.bottom - self.s(3.0)), rgba(RED, 1.0));
                return;
            }
        }
        g.text(&sub, &f.sub, rect(x0, mid - self.s(1.0), right, r.bottom - self.s(3.0)), t.muted);
    }

    /// Icono de chip (CPU) o de memoria (RAM) dibujado con líneas.
    fn draw_chip(&self, x: f32, cy: f32, side: f32, ram: bool) {
        let g = &self.gfx;
        let c = with_alpha(self.accent, 0.95);
        let body = rect(x + side * 0.18, cy - side * 0.32, x + side * 0.82, cy + side * 0.32);
        g.stroke_round(body, side * 0.1, c, self.s(1.3));
        if ram {
            for k in 0..3 {
                let lx = body.left + (body.right - body.left) * (0.28 + k as f32 * 0.22);
                g.line(lx, body.top + side * 0.15, lx, body.bottom - side * 0.15, c, self.s(1.1));
            }
        } else {
            for k in 0..3 {
                let ly = body.top + (body.bottom - body.top) * (0.25 + k as f32 * 0.25);
                g.line(x, ly, body.left, ly, c, self.s(1.1));
                g.line(body.right, ly, x + side, ly, c, self.s(1.1));
            }
            g.fill_round(inset(body, side * 0.18), side * 0.05, with_alpha(c, 0.6));
        }
    }

    // ------------------------------------------------------------------------------------ tooltip

    /// Muestra (o esconde) el tooltip encima de `anchor` (coordenadas de pantalla).
    fn show_tip(&mut self, key: Option<TipKey>, text: String, anchor: RECT) {
        if key == self.tip_for {
            return;
        }
        self.tip_for = key;
        let text = text.lines().next().unwrap_or("").trim().to_string();
        let Some(f) = self.fonts.as_ref() else { return };
        if key.is_none() || text.is_empty() {
            unsafe {
                let _ = ShowWindow(self.tip, SW_HIDE);
            }
            return;
        }
        let tw = self.gfx.measure(&text, &f.tip).min(self.s(360.0));
        let (w, h) = ((tw + self.s(22.0)).ceil() as i32, self.s(28.0).ceil() as i32);
        let x = (anchor.left + anchor.right) / 2 - w / 2;
        let y = anchor.top - h - self.s(8.0) as i32;
        let theme = self.theme;
        let s = self.scale;
        crate::popup::render(self.tip, &self.gfx, x, y, w, h, |g| {
            let full = rect(0.0, 0.0, w as f32, h as f32);
            let menu = Color { a: 0.97, ..theme.menu };
            g.glass(full, h as f32 / 2.0, menu, theme.border.max_alpha(0.16), theme.sheen.max(0.1));
            g.text(&text, &f.tip, rect(6.0 * s, 0.0, w as f32 - 6.0 * s, h as f32), theme.text);
        });
        unsafe {
            // Por encima del panel ^ (que tiene el foco y queda arriba de las demás ventanas fijas).
            let _ = SetWindowPos(
                self.tip,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
    }

    fn system_tip(&self) -> String {
        let net = match self.net {
            sys::Net::Wifi(_, true) => "Wi-Fi: con internet",
            sys::Net::Wifi(_, false) => "Wi-Fi: sin internet",
            sys::Net::Ethernet(true) => "Ethernet: con internet",
            sys::Net::Ethernet(false) => "Ethernet: sin internet",
            sys::Net::Offline => "Sin conexión",
            sys::Net::Unknown => "Red",
        };
        let mut parts = vec![net.to_string()];
        if let Some(v) = &self.volume {
            let (level, muted) = v.level();
            parts.push(if muted { "Volumen: silenciado".into() } else { format!("Volumen: {level:.0} %") });
        }
        if let Some((pct, charging)) = self.battery {
            parts.push(format!("Batería: {pct} %{}", if charging { " (cargando)" } else { "" }));
        }
        parts.join("  ·  ")
    }

    /// Tooltip de lo que está bajo el mouse en el dock.
    fn update_tooltip(&mut self) {
        if self.tray.open {
            return; // el panel maneja su propio tooltip
        }
        let pressed = self.pressed.is_some();
        let target = match self.hover {
            // Con ventanas abiertas, el nombre ya sale en la vista previa.
            Some(Action::App(i)) if self.cfg.tooltips && !pressed => self
                .apps
                .get(i)
                .filter(|a| !(self.cfg.previews && !a.windows.is_empty()))
                .map(|a| (TipKey::App(i), a.name.clone())),
            Some(Action::TrayIcon(id)) if !pressed => match self.tray_tip(id) {
                Some((tip, false)) => Some((TipKey::Tray(id), tip)),
                _ => None,
            },
            Some(Action::Widget(W::System)) if !pressed => Some((TipKey::System, self.system_tip())),
            _ => None,
        };
        let anchor = self.hover.and_then(|a| self.rect_of(a)).map(|r| self.screen_rect(r)).unwrap_or_default();
        match target {
            Some((key, text)) => self.show_tip(Some(key), text, anchor),
            None => self.show_tip(None, String::new(), anchor),
        }
    }

    // ------------------------------------------------------------------------------------ panel ^

    fn tray_cell(&self, i: usize) -> D2D_RECT_F {
        let p = &self.tray;
        let (col, row) = ((i % p.cols) as f32, (i / p.cols) as f32);
        rect(p.pad + col * p.cell, p.pad + row * p.cell, p.pad + (col + 1.0) * p.cell, p.pad + (row + 1.0) * p.cell)
    }

    fn size_tray_panel(&mut self) {
        let s = self.scale;
        let n = self.tray.items.len();
        self.tray.cell = 40.0 * s;
        self.tray.pad = 8.0 * s;
        self.tray.cols = n.clamp(1, 5);
        let rows = n.div_ceil(self.tray.cols).max(1);
        if n == 0 {
            self.tray.w = (200.0 * s) as i32;
            self.tray.h = (48.0 * s) as i32;
        } else {
            self.tray.w = (self.tray.cols as f32 * self.tray.cell + 2.0 * self.tray.pad).ceil() as i32;
            self.tray.h = (rows as f32 * self.tray.cell + 2.0 * self.tray.pad).ceil() as i32;
        }
        // Centrado sobre el ^, como en Windows 11.
        let anchor = self.rect_of(Action::Widget(W::Tray)).unwrap_or(rect(self.w as f32, 0.0, self.w as f32, 0.0));
        let cx = self.x + ((anchor.left + self.tray_chevron_w() / 2.0) as i32);
        let screen_right = self.x + self.w;
        self.tray.x = (cx - self.tray.w / 2).min(screen_right - self.tray.w).max(self.x);
        self.tray.y = self.y - self.tray.h - self.s(10.0) as i32;
    }

    fn tray_open(&mut self) {
        let now = unsafe { GetTickCount64() };
        if self.tray.open {
            self.tray_close();
            return;
        }
        if now.saturating_sub(self.tray.closed_at) < 300 {
            return; // el clic que acaba de cerrarlo
        }
        self.show_tip(None, String::new(), RECT::default());
        self.tray.open = true;
        self.tray.hover = None;
        self.tray.pressed = None;
        self.tray.items.clear();
        self.sync_tray(); // llena items y convierte los íconos que faltan
        self.size_tray_panel();
        self.render_tray();
        self.publish_tray_rects();
        unsafe {
            let _ = ShowWindow(self.tray.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.tray.hwnd);
        }
        self.invalidate();
    }

    fn tray_close(&mut self) {
        if !self.tray.open {
            return;
        }
        self.tray.open = false;
        self.tray.closed_at = unsafe { GetTickCount64() };
        self.tray.items.clear();
        self.tray.hover = None;
        self.tray_hover_changed(None);
        self.show_tip(None, String::new(), RECT::default());
        unsafe {
            let _ = ShowWindow(self.tray.hwnd, SW_HIDE);
        }
        // Los íconos del panel ya no se ven: se liberan sus imágenes.
        let inline = self.tray_inline.clone();
        self.tray_bmps.retain(|id, _| inline.contains(id));
        self.publish_tray_rects();
        self.invalidate();
    }

    fn render_tray(&self) {
        let Some(f) = self.fonts.as_ref() else { return };
        let t = self.theme;
        let p = &self.tray;
        let s = self.scale;
        let cells: Vec<D2D_RECT_F> = (0..p.items.len()).map(|i| self.tray_cell(i)).collect();
        crate::popup::render(p.hwnd, &self.gfx, p.x, p.y, p.w, p.h, |g| {
            let full = rect(0.0, 0.0, p.w as f32, p.h as f32);
            let menu = Color { a: 0.97, ..t.menu };
            g.glass(full, 12.0 * s, menu, t.border.max_alpha(0.16), t.sheen.max(0.12));
            if p.items.is_empty() {
                g.text("No hay íconos ocultos", &f.sub, full, t.muted);
                return;
            }
            for (i, id) in p.items.iter().enumerate() {
                let cell = cells[i];
                if p.hover == Some(i) {
                    let a = if p.pressed == Some(i) { 0.14 } else { 0.09 };
                    g.fill_round(inset(cell, 2.0 * s), 6.0 * s, with_alpha(t.text, a));
                }
                let side = 16.0 * s;
                let (cx, cy) = ((cell.left + cell.right) / 2.0, (cell.top + cell.bottom) / 2.0);
                let ir = rect(cx - side / 2.0, cy - side / 2.0, cx + side / 2.0, cy + side / 2.0);
                if let Some(Some(b)) = self.tray_bmps.get(id).map(|b| &b.1) {
                    g.bitmap(b, ir, 1.0);
                }
            }
        });
    }

    fn tray_hit(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.tray.items.len()).find(|&i| contains(&self.tray_cell(i), x as f32, y as f32))
    }

    /// Tooltip del panel (encima de la celda).
    fn tray_panel_tip(&mut self) {
        let Some(i) = self.tray.hover.filter(|_| self.tray.pressed.is_none()) else {
            self.show_tip(None, String::new(), RECT::default());
            return;
        };
        let Some(&id) = self.tray.items.get(i) else { return };
        let c = self.tray_cell(i);
        let anchor = RECT {
            left: self.tray.x + c.left as i32,
            top: self.tray.y + c.top as i32,
            right: self.tray.x + c.right as i32,
            bottom: self.tray.y + c.bottom as i32,
        };
        match self.tray_tip(id) {
            Some((tip, false)) => self.show_tip(Some(TipKey::Tray(id)), tip, anchor),
            _ => self.show_tip(None, String::new(), anchor),
        }
    }

    // ------------------------------------------------------------------------------------ clics

    fn click(&mut self, action: Action) -> After {
        match action {
            Action::Start => send_win(None),
            Action::MediaToggle => widgets::media_cmd(MediaCmd::Toggle),
            Action::MediaNext => widgets::media_cmd(MediaCmd::Next),
            Action::TrayIcon(_) => {}
            Action::Widget(wd) => match wd {
                W::Search => send_win(Some(vk(b'S'))),
                W::Clock | W::Calendar => send_win(Some(vk(b'N'))),
                W::Tray => return After::TrayToggle,
                W::Claude => {
                    widgets::claude_refresh();
                    return After::Open("https://claude.ai/settings/usage".into());
                }
                W::Cpu | W::Ram => return After::Open("taskmgr.exe".into()),
                W::Volume | W::System => send_win(Some(vk(b'A'))),
                W::Language => send_win(Some(VK_SPACE)),
                W::Media => {
                    // Trae al frente la app que reproduce.
                    let exe = self.media.exe.clone();
                    if !exe.is_empty() {
                        if let Some(app) = self.apps.iter().find(|a| a.key.ends_with(&format!("\\{exe}")) && !a.windows.is_empty()) {
                            apps::activate(app.windows[0]);
                        }
                    }
                }
            },
            Action::App(i) => {
                let Some(app) = self.apps.get(i) else { return After::Nothing };
                if app.windows.is_empty() {
                    return After::Launch(app.path.clone());
                }
                let fg = self.fg_at_down;
                match app.windows.iter().position(|&h| h == fg) {
                    Some(_) if app.windows.len() == 1 => apps::minimize(fg),
                    Some(pos) => apps::activate(app.windows[(pos + 1) % app.windows.len()]),
                    None => apps::activate(app.windows[0]),
                }
            }
        }
        After::Nothing
    }

    fn set_paused(&mut self, paused: bool) {
        if paused == self.paused {
            return;
        }
        self.paused = paused;
        self.tray_close();
        self.hide_preview();
        unsafe {
            if paused {
                let _ = ShowWindow(self.tip, SW_HIDE);
                self.appbar_remove();
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                taskbar::show_native();
            } else {
                taskbar::hide_native();
                self.appbar_register();
                self.place();
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.refresh_apps();
            }
        }
    }

    fn handle(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> (Option<LRESULT>, After) {
        let done = Some(LRESULT(0));
        if msg == SHELL_MSG.load(Ordering::Relaxed) {
            match wparam.0 as u32 {
                1 | 2 | 13 => self.schedule_refresh(),
                4 | 0x8004 => {
                    self.active = HWND(lparam.0 as *mut _);
                    if !self.apps.iter().any(|a| a.windows.contains(&self.active)) {
                        self.schedule_refresh();
                    }
                    if self.cfg.has("language") {
                        self.lang = sys::keyboard_language(self.active);
                    }
                    self.invalidate();
                }
                // HSHELL_LANGUAGE
                8 => {
                    if self.cfg.has("language") {
                        self.lang = sys::keyboard_language(apps::foreground());
                        self.invalidate();
                    }
                }
                _ => {}
            }
            return (done, After::Nothing);
        }
        if msg == TASKBAR_CREATED.load(Ordering::Relaxed) {
            if notify::own_broadcast() {
                return (done, After::Nothing); // lo mandamos nosotros para recibir los íconos
            }
            // Explorer se reinició: en un momento recuperamos los íconos de la bandeja.
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_TRAYHOST, 1500, None);
            }
            self.hook_taskbar();
            if !self.paused {
                taskbar::hide_native();
                self.appbar_register();
                self.place();
            }
            self.schedule_refresh();
            return (done, After::Nothing);
        }
        match msg {
            WM_PAINT => {
                self.paint();
                (done, After::Nothing)
            }
            WM_ERASEBKGND => (Some(LRESULT(1)), After::Nothing),
            WM_DATA => {
                self.pull_data();
                (done, After::Nothing)
            }
            WM_TRAY_CHANGED => {
                self.sync_tray();
                (done, After::Nothing)
            }
            WM_SYSTEM | WM_POWERBROADCAST => {
                if self.cfg.has("system") {
                    self.refresh_system();
                }
                (Some(LRESULT(1)), After::Nothing)
            }
            WM_MOUSEMOVE => {
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tracking = true;
                }
                let hover = self.hit_at(loword(lparam), hiword(lparam));
                if hover != self.hover {
                    self.hover = hover;
                    let tray_id = match hover {
                        Some(Action::TrayIcon(id)) => Some(id),
                        _ => None,
                    };
                    self.tray_hover_changed(tray_id);
                    self.invalidate();
                    self.update_tooltip();
                    self.preview_hover_changed();
                }
                (done, After::Nothing)
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                self.hover = None;
                self.tray_hover_changed(None);
                self.pressed = None;
                self.invalidate();
                self.update_tooltip();
                self.preview_hover_changed();
                (done, After::Nothing)
            }
            WM_LBUTTONDOWN => {
                self.fg_at_down = apps::foreground();
                self.pressed = self.hit_at(loword(lparam), hiword(lparam));
                self.hide_preview();
                if self.pressed.is_none() {
                    // Clic en una zona vacía: el dock toma el foco y ninguna ventana queda activa, como la barra de Windows.
                    let _ = unsafe { SetForegroundWindow(self.hwnd) };
                }
                if let Some(Action::TrayIcon(id)) = self.pressed {
                    self.tray_mouse(id, WM_LBUTTONDOWN);
                }
                self.update_tooltip();
                self.invalidate();
                (done, After::Nothing)
            }
            WM_RBUTTONDOWN => {
                self.pressed = self.hit_at(loword(lparam), hiword(lparam));
                if let Some(Action::TrayIcon(id)) = self.pressed {
                    self.tray_mouse(id, WM_RBUTTONDOWN);
                    self.update_tooltip();
                    self.invalidate();
                }
                (done, After::Nothing)
            }
            WM_LBUTTONUP => {
                let hit = self.hit_at(loword(lparam), hiword(lparam));
                let pressed = self.pressed.take();
                self.invalidate();
                match (hit, pressed) {
                    (Some(Action::TrayIcon(id)), Some(Action::TrayIcon(p))) if id == p => {
                        self.tray_mouse(id, WM_LBUTTONUP);
                        (done, After::Nothing)
                    }
                    (Some(a), Some(b)) if a == b => (done, self.click(a)),
                    _ => (done, After::Nothing),
                }
            }
            WM_MBUTTONUP => {
                match self.hit_at(loword(lparam), hiword(lparam)) {
                    Some(Action::App(i)) => {
                        if let Some(app) = self.apps.get(i) {
                            return (done, After::Launch(app.path.clone()));
                        }
                    }
                    Some(Action::Widget(W::Volume)) | Some(Action::Widget(W::System)) => {
                        if let Some(v) = &self.volume {
                            v.toggle_mute();
                        }
                    }
                    Some(Action::TrayIcon(id)) => self.tray_mouse(id, WM_MBUTTONUP),
                    _ => {}
                }
                (done, After::Nothing)
            }
            WM_MOUSEWHEEL => {
                let mut pt = POINT { x: loword(lparam), y: hiword(lparam) };
                unsafe {
                    let _ = ScreenToClient(self.hwnd, &mut pt);
                }
                let delta = ((wparam.0 >> 16) & 0xffff) as u16 as i16;
                match self.hit_at(pt.x, pt.y) {
                    Some(Action::Widget(W::Volume)) | Some(Action::Widget(W::System)) => {
                        if let Some(v) = &self.volume {
                            v.step(if delta > 0 { 2.0 } else { -2.0 });
                        }
                        if self.tip_for == Some(TipKey::System) {
                            self.tip_for = None; // actualiza el porcentaje del tooltip
                            self.update_tooltip();
                        }
                    }
                    Some(Action::Widget(W::Media)) | Some(Action::MediaToggle) | Some(Action::MediaNext) => {
                        widgets::media_cmd(if delta > 0 { MediaCmd::Previous } else { MediaCmd::Next });
                    }
                    _ => {}
                }
                (done, After::Nothing)
            }
            WM_TIMER => {
                match wparam.0 {
                    TIMER_CLOCK => {
                        self.schedule_clock();
                        // Una vez por minuto: señal del Wi-Fi y batería (cambian sin aviso), y que nuestra
                        // bandeja siga siendo la que reciben las apps.
                        notify::ensure_on_top();
                        if self.cfg.has("system") {
                            self.refresh_system();
                        }
                        self.invalidate();
                    }
                    TIMER_TRAYHOST => {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_TRAYHOST);
                        }
                        notify::on_explorer_restarted();
                    }
                    TIMER_REFRESH => {
                        unsafe {
                            let _ = KillTimer(Some(self.hwnd), TIMER_REFRESH);
                        }
                        self.refresh_apps();
                    }
                    TIMER_PREVIEW_SHOW | TIMER_PREVIEW_HIDE => self.preview_timer(wparam.0),
                    TIMER_SYS => {
                        self.cpu.sample();
                        self.ram = sys::ram_percent();
                        self.invalidate();
                    }
                    _ => {}
                }
                (done, After::Nothing)
            }
            WM_HOTKEY => match wparam.0 as i32 {
                HOTKEY_QUIT => (done, After::Quit),
                HOTKEY_PAUSE => (done, After::Pause),
                _ => (done, After::Nothing),
            },
            WM_TOGGLE_PAUSE => (done, After::Pause),
            WM_APPBAR => {
                match wparam.0 as u32 {
                    ABN_POSCHANGED => self.place(),
                    ABN_FULLSCREENAPP => {
                        let full = lparam.0 != 0;
                        if full != self.fullscreen && !self.paused {
                            self.fullscreen = full;
                            unsafe {
                                if full {
                                    self.tray_close();
                                    let _ = ShowWindow(self.tip, SW_HIDE);
                                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                                } else {
                                    let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                                    self.place();
                                }
                            }
                        }
                    }
                    _ => {}
                }
                (done, After::Nothing)
            }
            WM_DISPLAYCHANGE | WM_DPICHANGED => {
                self.place();
                (done, After::Nothing)
            }
            // Cambió el tema o los efectos de transparencia de Windows.
            WM_SETTINGCHANGE => {
                let area = if lparam.0 != 0 {
                    unsafe { PCWSTR(lparam.0 as *const u16).to_string().unwrap_or_default() }
                } else {
                    String::new()
                };
                if area == "ImmersiveColorSet" {
                    self.apply_config();
                }
                (None, After::Nothing)
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    taskbar::show_native();
                }
                (done, After::Nothing)
            }
            WM_CLOSE => (done, After::Quit),
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                (done, After::Nothing)
            }
            _ => (None, After::Nothing),
        }
    }

    /// Mensajes del panel `^`: los clics van directo a la app dueña del ícono.
    fn handle_tray(&mut self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_ACTIVATE => {
                if wparam.0 & 0xffff == 0 {
                    self.tray_close();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let hover = if msg == WM_MOUSELEAVE {
                    None
                } else {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.tray.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    self.tray_hit(loword(lparam), hiword(lparam))
                };
                if hover != self.tray.hover && self.tray.open {
                    self.tray.hover = hover;
                    if hover.is_none() {
                        self.tray.pressed = None;
                    }
                    let id = hover.and_then(|i| self.tray.items.get(i).copied());
                    self.tray_hover_changed(id);
                    self.render_tray();
                    self.tray_panel_tip();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                let hit = self.tray_hit(loword(lparam), hiword(lparam));
                let id = hit.and_then(|i| self.tray.items.get(i).copied());
                if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN) {
                    self.tray.pressed = hit;
                    self.show_tip(None, String::new(), RECT::default());
                } else {
                    self.tray.pressed = None;
                }
                self.render_tray();
                if let Some(id) = id {
                    self.tray_mouse(id, msg);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

trait MaxAlpha {
    fn max_alpha(self, a: f32) -> Color;
}
impl MaxAlpha for Color {
    fn max_alpha(self, a: f32) -> Color {
        if self.a >= a {
            self
        } else {
            Color { r: 1.0, g: 1.0, b: 1.0, a }
        }
    }
}

enum Outcome {
    NoDock,
    Busy,
    Done(Option<LRESULT>, After),
}

fn with_dock<R>(f: impl FnOnce(&mut Dock) -> R) -> Option<R> {
    DOCK.with(|c| c.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn run_after(hwnd: HWND, after: After) {
    match after {
        After::Nothing => {}
        After::Launch(path) => apps::launch(&path),
        After::Open(url) => open_url(&url),
        After::Pause => {
            with_dock(|d| {
                let paused = d.paused;
                d.set_paused(!paused);
            });
        }
        After::TrayToggle => {
            with_dock(|d| d.tray_open());
        }
        After::Quit => quit(hwnd),
    }
}

fn quit(hwnd: HWND) {
    with_dock(|d| {
        d.tray_close();
        d.appbar_remove();
        if let Some(h) = d.hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    });
    taskbar::show_native();
    // Devuelve los íconos de la bandeja a Explorer.
    notify::stop();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

// ---------------------------------------------------------------------------------------- menú

fn read_clipboard(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let result = (|| {
            let handle = GetClipboardData(13 /* CF_UNICODETEXT */).ok()?;
            let global = HGLOBAL(handle.0);
            let ptr = GlobalLock(global) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let text = PCWSTR(ptr).to_string().ok();
            let _ = GlobalUnlock(global);
            text
        })();
        let _ = CloseClipboard();
        result
    }
}

fn pick_image(hwnd: HWND) -> Option<String> {
    let mut buf = [0u16; 1024];
    let filter: Vec<u16> = "Imágenes\0*.png;*.jpg;*.jpeg;*.gif;*.bmp;*.ico\0Todos los archivos\0*.*\0\0".encode_utf16().collect();
    let title = apps::wide("Imagen para el botón de Inicio");
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST,
        ..Default::default()
    };
    unsafe {
        if !GetOpenFileNameW(&mut ofn).as_bool() {
            return None;
        }
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buf[..len]))
}

const ID_OPEN: usize = 1;
const ID_CLOSE: usize = 2;
const ID_PAUSE: usize = 3;
const ID_QUIT: usize = 4;
const ID_THEME: usize = 100;
const ID_GLASS: usize = 150;
const ID_SIZE: usize = 200;
const ID_ACCENT: usize = 300;
const ID_WIDGET: usize = 400;
const ID_FULL: usize = 500;
const ID_TIPS: usize = 501;
const ID_24H: usize = 502;
const ID_CENTER: usize = 503;
const ID_SYSCOLORS: usize = 504;
const ID_PREVIEWS: usize = 505;
const ID_UPDATE: usize = 506;
const ID_AUTOSTART: usize = 507;
const ID_TASKMGR: usize = 550;
const ID_TASKBAR_SETTINGS: usize = 551;
const ID_DESKTOP: usize = 552;
const ID_WINX: usize = 553;
const ID_START_PICK: usize = 510;
const ID_START_RESET: usize = 511;
const ID_CAL_PASTE: usize = 520;
const ID_CAL_REMOVE: usize = 521;
const ID_CFG_OPEN: usize = 530;
const ID_CFG_RELOAD: usize = 531;
const ID_CLAUDE_PAGE: usize = 540;
const ID_TRAY: usize = 600;
/// Elementos de la lista de saltos y de los menús de configuración.
const ID_JUMP: usize = 1000;

fn add(menu: HMENU, id: usize, text: &str, checked: bool) {
    let wtext = apps::wide(text);
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | if checked { MF_CHECKED } else { Default::default() }, id, PCWSTR(wtext.as_ptr()));
    }
}

fn submenu(menu: HMENU, text: &str) -> HMENU {
    unsafe {
        let sub = CreatePopupMenu().unwrap_or_default();
        let wtext = apps::wide(text);
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, PCWSTR(wtext.as_ptr()));
        sub
    }
}

fn separator(menu: HMENU) {
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

/// Muestra un menú encima del dock, centrado en `x`, y devuelve el comando elegido (0 si ninguno). Destruye el menú.
fn track(hwnd: HWND, menu: HMENU, x: i32) -> usize {
    unsafe {
        let gap = with_dock(|d| d.s(6.0) as i32).unwrap_or(6);
        let mut pt = POINT { x, y: 0 };
        let _ = ClientToScreen(hwnd, &mut pt);
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_CENTERALIGN | TPM_RIGHTBUTTON;
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y - gap, None, hwnd, None).0 as usize;
        let _ = DestroyMenu(menu);
        cmd
    }
}

/// Texto para un menú: `&` literal y largo acotado, como la barra de Windows.
fn menu_text(s: &str) -> String {
    let mut t: String = s.chars().take(56).collect();
    if s.chars().count() > 56 {
        t.push('…');
    }
    t.replace('&', "&&")
}

fn add_with_icon(menu: HMENU, id: usize, text: &str, icon: Option<windows::Win32::Graphics::Gdi::HBITMAP>) {
    add(menu, id, &menu_text(text), false);
    if let Some(bmp) = icon {
        let info = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_BITMAP,
            hbmpItem: bmp,
            ..Default::default()
        };
        unsafe {
            let _ = SetMenuItemInfoW(menu, id as u32, false, &info);
        }
    }
}

fn header(menu: HMENU, text: &str) {
    let w = apps::wide(&menu_text(text));
    unsafe {
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(w.as_ptr()));
    }
}

/// Clic derecho en una app: su lista de saltos (tareas, recientes…), abrir y cerrar, igual que en Windows.
fn app_menu(hwnd: HWND, x: i32, i: usize) {
    let Some((name, path, windows, scale, center)) = with_dock(|d| {
        let center = d.hits.iter().find(|h| h.action == Action::App(i)).map(|h| ((h.rect.left + h.rect.right) / 2.0) as i32);
        d.apps.get(i).map(|a| (a.name.clone(), a.path.clone(), a.windows.clone(), d.scale, center.unwrap_or(x)))
    })
    .flatten() else {
        return;
    };
    let px = (16.0 * scale).round() as i32;
    let id = match path.strip_prefix("shell:AppsFolder\\") {
        Some(id) => Some(id.to_string()),
        None => jumplist::app_id(path.to_lowercase().ends_with(".lnk").then_some(path.as_str()), windows.first().copied()),
    };
    let list = jumplist::load(id, px);
    let app_icon = jumplist::file_image(&path, px);
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    let mut entries = Vec::new();
    for cat in &list.categories {
        header(menu, &cat.name);
        for e in &cat.entries {
            match e {
                Some(e) => {
                    add_with_icon(menu, ID_JUMP + entries.len(), &e.title, e.icon);
                    entries.push(e);
                }
                None => separator(menu),
            }
        }
        separator(menu);
    }
    add_with_icon(menu, ID_OPEN, &name, app_icon);
    match windows.len() {
        0 => {}
        1 => add(menu, ID_CLOSE, "Cerrar ventana", false),
        n => add(menu, ID_CLOSE, &format!("Cerrar las {n} ventanas"), false),
    }
    let cmd = track(hwnd, menu, center);
    if let Some(b) = app_icon {
        unsafe {
            let _ = DeleteObject(b.into());
        }
    }
    match cmd {
        ID_OPEN => apps::launch(&path),
        ID_CLOSE => windows.iter().for_each(|&h| apps::close(h)),
        c if c >= ID_JUMP => {
            if let Some(e) = entries.get(c - ID_JUMP) {
                e.invoke();
            }
        }
        _ => {}
    }
}

/// Clic derecho en red/volumen/batería o en el reloj: los accesos de Windows a su configuración.
fn settings_menu(hwnd: HWND, x: i32, w: W) {
    let battery = with_dock(|d| d.battery.is_some()).unwrap_or(false);
    let mut items: Vec<(&str, &str)> = Vec::new();
    match w {
        W::Clock => {
            items.push(("Ajustar fecha y hora", "ms-settings:dateandtime"));
            items.push(("Configuración de notificaciones", "ms-settings:notifications"));
        }
        W::Volume => {
            items.push(("Abrir el mezclador de volumen", "ms-settings:apps-volume"));
            items.push(("Configuración de sonido", "ms-settings:sound"));
        }
        _ => {
            items.push(("Configuración de red e Internet", "ms-settings:network"));
            items.push(("", ""));
            items.push(("Abrir el mezclador de volumen", "ms-settings:apps-volume"));
            items.push(("Configuración de sonido", "ms-settings:sound"));
            if battery {
                items.push(("", ""));
                items.push(("Configuración de energía y batería", "ms-settings:batterysaver"));
            }
        }
    }
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else { return };
    for (i, (text, _)) in items.iter().enumerate() {
        if text.is_empty() {
            separator(menu);
        } else {
            add(menu, ID_JUMP + i, text, false);
        }
    }
    let cmd = track(hwnd, menu, x);
    if let Some((_, uri)) = cmd.checked_sub(ID_JUMP).and_then(|i| items.get(i)) {
        open_url(uri);
    }
}

/// Qué menú corresponde al clic derecho en (x, y), como en la barra de Windows.
fn right_click(hwnd: HWND, x: i32, y: i32) {
    match with_dock(|d| d.hit_at(x, y)).flatten() {
        Some(Action::App(i)) => app_menu(hwnd, x, i),
        // Inicio: el menú de Win+X (Administrador de tareas, Terminal, Apagar…).
        Some(Action::Start) => send_win(Some(VIRTUAL_KEY(b'X' as u16))),
        Some(Action::Widget(w @ (W::System | W::Volume | W::Clock))) => settings_menu(hwnd, x, w),
        _ => show_menu(hwnd, x, y),
    }
}

/// Menú del dock (temas, widgets…): clic derecho en un espacio libre o en una tarjeta.
fn show_menu(hwnd: HWND, x: i32, y: i32) {
    struct Info {
        on_claude: bool,
        paused: bool,
        cfg: Config,
        /// (exe, nombre, junto al reloj)
        tray: Vec<(String, String, bool)>,
    }
    let info = DOCK.with(|c| {
        let d = c.try_borrow().ok()?;
        let d = d.as_ref()?;
        let hit = d.hit_at(x, y);
        let mut tray: Vec<(String, String, bool)> = notify::with_icons(|icons| {
            icons
                .iter()
                .filter(|i| !i.hidden && !i.exe.is_empty())
                .map(|i| {
                    let stem = std::path::Path::new(&i.exe).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let tip = i.tip.lines().next().unwrap_or("").trim().to_string();
                    let label = if tip.is_empty() { stem } else { tip.chars().take(48).collect() };
                    (i.exe.clone(), label, d.tray_is_inline(&i.exe))
                })
                .collect()
        })
        .unwrap_or_default();
        let mut seen = HashSet::new();
        tray.retain(|(exe, _, _)| seen.insert(exe.clone()));
        tray.sort_by_key(|t| t.1.to_lowercase());
        Some(Info { on_claude: hit == Some(Action::Widget(W::Claude)), paused: d.paused, cfg: d.cfg.clone(), tray })
    });
    let Some(info) = info else { return };
    let cfg = &info.cfg;
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        if info.on_claude {
            add(menu, ID_CLAUDE_PAGE, "Ver uso en claude.ai", false);
            separator(menu);
        }
        // Lo mismo que ofrece la barra de Windows, arriba del todo.
        add(menu, ID_TASKMGR, "Administrador de tareas", false);
        add(menu, ID_TASKBAR_SETTINGS, "Configuración de la barra de tareas", false);
        add(menu, ID_DESKTOP, "Mostrar el escritorio", false);
        add(menu, ID_WINX, "Más opciones de Windows (Win+X)", false);
        separator(menu);

        let themes = submenu(menu, "Tema");
        for (i, (id, name)) in config::THEMES.iter().enumerate() {
            add(themes, ID_THEME + i, name, cfg.theme == *id);
        }
        if matches!(cfg.theme.as_str(), "liquid-glass" | "matte-glass") {
            let glass = submenu(menu, "Vidrio");
            for (i, (id, name)) in config::GLASS.iter().enumerate() {
                add(glass, ID_GLASS + i, name, cfg.glass == *id);
            }
        }
        add(menu, ID_SYSCOLORS, "Aplicar el tema también a Windows", cfg.system_colors);
        let sizes = submenu(menu, "Tamaño");
        for (i, (id, name)) in config::SIZES.iter().enumerate() {
            add(sizes, ID_SIZE + i, name, cfg.size == *id);
        }
        let accents = submenu(menu, "Color de acento");
        for (i, (hex, name)) in config::ACCENTS.iter().enumerate() {
            add(accents, ID_ACCENT + i, name, cfg.accent.eq_ignore_ascii_case(hex));
        }
        let widgets_menu = submenu(menu, "Widgets");
        for (i, (id, name)) in config::ALL_WIDGETS.iter().enumerate() {
            add(widgets_menu, ID_WIDGET + i, name, cfg.has(id));
        }
        let start = submenu(menu, "Botón de Inicio");
        add(start, ID_START_PICK, "Elegir imagen…", false);
        add(start, ID_START_RESET, "Usar las cuatro casillas", cfg.start_image.is_empty());
        let cal = submenu(menu, "Calendario");
        add(cal, ID_CAL_PASTE, "Pegar enlace iCal (.ics) del portapapeles", false);
        if !cfg.calendar_ics.is_empty() {
            add(cal, ID_CAL_REMOVE, "Quitar enlace", false);
        }
        if cfg.has("tray") && !info.tray.is_empty() {
            let icons = submenu(menu, "Íconos junto al reloj");
            for (i, (_, label, inline)) in info.tray.iter().enumerate().take(100) {
                add(icons, ID_TRAY + i, label, *inline);
            }
        }
        add(menu, ID_CENTER, "Apps centradas", cfg.center_apps);
        add(menu, ID_FULL, "Ancho completo", cfg.full_width);
        add(menu, ID_TIPS, "Mostrar nombres al pasar el mouse", cfg.tooltips);
        add(menu, ID_PREVIEWS, "Vista previa de las ventanas", cfg.previews);
        add(menu, ID_AUTOSTART, "Iniciar con Windows", crate::autostart::enabled());
        add(menu, ID_UPDATE, "Actualizar automáticamente", cfg.auto_update);
        add(menu, ID_24H, "Reloj de 24 horas", cfg.clock_24h);
        separator(menu);
        add(menu, ID_CFG_OPEN, "Abrir archivo de configuración", false);
        add(menu, ID_CFG_RELOAD, "Recargar configuración", false);
        separator(menu);
        add(menu, ID_PAUSE, if info.paused { "Volver al dock" } else { "Usar la barra de Windows\tCtrl+Alt+Shift+D" }, false);
        add(menu, ID_QUIT, "Salir y restaurar la barra\tCtrl+Alt+Shift+R", false);

        let cmd = track(hwnd, menu, x);
        if (ID_TRAY..ID_TRAY + 100).contains(&cmd) {
            if let Some((exe, _, inline)) = info.tray.get(cmd - ID_TRAY) {
                let (exe, inline) = (exe.clone(), *inline);
                with_dock(|d| {
                    d.cfg.tray_show.retain(|e| *e != exe);
                    d.cfg.tray_hide.retain(|e| *e != exe);
                    if inline {
                        d.cfg.tray_hide.push(exe);
                    } else {
                        d.cfg.tray_show.push(exe);
                    }
                    d.save_and_apply();
                });
            }
            return;
        }
        menu_command(hwnd, cmd);
    }
}

fn menu_command(hwnd: HWND, cmd: usize) {
    let pick = |list: &[(&str, &str)], base: usize| list.get(cmd.wrapping_sub(base)).map(|(id, _)| id.to_string());
    match cmd {
        0 => {}
        ID_PAUSE => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_TOGGLE_PAUSE, WPARAM(0), LPARAM(0));
        },
        ID_QUIT => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        ID_TASKMGR => open_url("taskmgr.exe"),
        ID_TASKBAR_SETTINGS => open_url("ms-settings:taskbar"),
        ID_DESKTOP => send_win(Some(VIRTUAL_KEY(b'D' as u16))),
        ID_WINX => send_win(Some(VIRTUAL_KEY(b'X' as u16))),
        ID_CLAUDE_PAGE => open_url("https://claude.ai/settings/usage"),
        ID_START_PICK => {
            if let Some(path) = pick_image(hwnd) {
                with_dock(|d| {
                    d.cfg.start_image = path;
                    d.save_and_apply();
                });
            }
        }
        ID_CAL_PASTE => {
            let text = read_clipboard(hwnd).unwrap_or_default();
            let url = text.trim().replacen("webcal://", "https://", 1);
            if url.starts_with("https://") || url.starts_with("http://") {
                with_dock(|d| {
                    d.cfg.calendar_ics = url;
                    d.save_and_apply();
                });
            }
        }
        ID_CFG_OPEN => {
            let path = apps::wide(&config::config_path_string());
            unsafe {
                ShellExecuteW(None, w!("open"), w!("notepad.exe"), PCWSTR(path.as_ptr()), PCWSTR::null(), SW_SHOWNORMAL);
            }
        }
        _ => {
            with_dock(|d| {
                match cmd {
                    c if (ID_THEME..ID_THEME + config::THEMES.len()).contains(&c) => {
                        d.cfg.theme = pick(config::THEMES, ID_THEME).unwrap_or_default()
                    }
                    c if (ID_GLASS..ID_GLASS + config::GLASS.len()).contains(&c) => {
                        d.cfg.glass = pick(config::GLASS, ID_GLASS).unwrap_or_default()
                    }
                    c if (ID_SIZE..ID_SIZE + config::SIZES.len()).contains(&c) => {
                        d.cfg.size = pick(config::SIZES, ID_SIZE).unwrap_or_default()
                    }
                    c if (ID_ACCENT..ID_ACCENT + config::ACCENTS.len()).contains(&c) => {
                        d.cfg.accent = pick(config::ACCENTS, ID_ACCENT).unwrap_or_default()
                    }
                    c if (ID_WIDGET..ID_WIDGET + config::ALL_WIDGETS.len()).contains(&c) => {
                        if let Some(id) = pick(config::ALL_WIDGETS, ID_WIDGET) {
                            d.cfg.toggle(&id);
                        }
                    }
                    ID_FULL => d.cfg.full_width = !d.cfg.full_width,
                    ID_TIPS => d.cfg.tooltips = !d.cfg.tooltips,
                    ID_24H => d.cfg.clock_24h = !d.cfg.clock_24h,
                    ID_CENTER => d.cfg.center_apps = !d.cfg.center_apps,
                    ID_SYSCOLORS => d.cfg.system_colors = !d.cfg.system_colors,
                    ID_PREVIEWS => d.cfg.previews = !d.cfg.previews,
                    ID_UPDATE => d.cfg.auto_update = !d.cfg.auto_update,
                    ID_AUTOSTART => crate::autostart::set(!crate::autostart::enabled()),
                    ID_START_RESET => d.cfg.start_image.clear(),
                    ID_CAL_REMOVE => d.cfg.calendar_ics.clear(),
                    ID_CFG_RELOAD => {
                        d.cfg = Config::load();
                        d.apply_config();
                        return;
                    }
                    _ => return,
                }
                d.save_and_apply();
                let colors = (ID_THEME..ID_THEME + config::THEMES.len()).contains(&cmd)
                    || (ID_ACCENT..ID_ACCENT + config::ACCENTS.len()).contains(&cmd);
                if cmd == ID_SYSCOLORS && !d.cfg.system_colors {
                    crate::syscolor::restore();
                } else if colors || cmd == ID_SYSCOLORS {
                    d.push_system_colors();
                }
            });
        }
    }
}

// ---------------------------------------------------------------------------------------- procedimientos de ventana

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_RBUTTONUP {
        // Sobre un ícono de la bandeja, el clic derecho es de la app (su propio menú), como en Windows.
        let on_tray = with_dock(|d| match d.hit_at(loword(lparam), hiword(lparam)) {
            Some(Action::TrayIcon(id)) => {
                d.pressed = None;
                d.invalidate();
                d.tray_mouse(id, WM_RBUTTONUP);
                true
            }
            _ => false,
        })
        .unwrap_or(false);
        if on_tray {
            return LRESULT(0);
        }
        with_dock(|d| {
            d.hover = None;
            d.update_tooltip();
        });
        right_click(hwnd, loword(lparam), hiword(lparam));
        return LRESULT(0);
    }
    let outcome = DOCK.with(|c| match c.try_borrow_mut() {
        Err(_) => Outcome::Busy,
        Ok(mut guard) => match guard.as_mut() {
            None => Outcome::NoDock,
            Some(d) => {
                let (res, after) = d.handle(msg, wparam, lparam);
                Outcome::Done(res, after)
            }
        },
    });
    match outcome {
        Outcome::Done(res, after) => {
            run_after(hwnd, after);
            res.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wparam, lparam))
        }
        Outcome::Busy => {
            if msg == WM_APPBAR
                || msg == SHELL_MSG.load(Ordering::Relaxed)
                || msg == WM_HOTKEY
                || msg == WM_DATA
                || msg == WM_TRAY_CHANGED
                || msg == WM_SYSTEM
            {
                let _ = PostMessageW(Some(hwnd), msg, wparam, lparam);
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        Outcome::NoDock => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn tray_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(1); // MA_ACTIVATE: el panel toma el foco para cerrarse al hacer clic afuera
    }
    match with_dock(|d| d.handle_tray(msg, wparam, lparam)).flatten() {
        Some(r) => r,
        None => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn run() -> Result<()> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("LucentLiteDock");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("LucentLite"),
            WS_POPUP,
            0,
            0,
            100,
            48,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let tip = crate::popup::create(w!("LucentLiteTip"), Some(tip_proc), WS_EX_NOACTIVATE | WS_EX_TRANSPARENT)?;
        let tray_hwnd = crate::popup::create(w!("LucentLiteTray"), Some(tray_proc), Default::default())?;

        SHELL_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Ordering::Relaxed);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        let cfg = Config::load();
        widgets::set_dock(hwnd);
        if cfg.has("media") || true {
            widgets::start_media();
        }
        widgets::start_claude();
        widgets::start_calendar(cfg.calendar_ics.clone());

        let dock = Dock {
            hwnd,
            preview: Preview { hwnd: preview::create_window()?, ..Default::default() },
            gfx: Gfx::new()?,
            theme: config::theme_for(&cfg),
            size: config::size(&cfg.size),
            accent: cfg.accent_color(),
            calendar_url: cfg.calendar_ics.clone(),
            cfg,
            fonts: None,
            scale: 1.0,
            x: 0,
            y: 0,
            w: 100,
            h: 48,
            region: (0, 0),
            apps: Vec::new(),
            order: Vec::new(),
            icons: HashMap::new(),
            lnk_cache: apps::PinCache::default(),
            exe_cache: HashMap::new(),
            lnk_ids: HashMap::new(),
            win_ids: HashMap::new(),
            names: HashMap::new(),
            hits: Vec::new(),
            sep_x: None,
            hover: None,
            pressed: None,
            tracking: false,
            fg_at_down: HWND::default(),
            active: apps::foreground(),
            paused: false,
            fullscreen: false,
            hook: None,
            media: MediaState::default(),
            art: None,
            claude: ClaudeState::default(),
            event: None,
            cpu: Cpu::default(),
            ram: 0.0,
            lang: String::new(),
            volume: None,
            start_bmp: None,
            tray_inline: Vec::new(),
            tray_bmps: HashMap::new(),
            tray_promoted: HashSet::new(),
            tray_structure: u64::MAX,
            tray_sig: Vec::new(),
            tray_last_click: (0, 0),
            tray_popup: None,
            net: sys::Net::Unknown,
            battery: None,
            netwatch: None,
            tip,
            tip_for: None,
            tray: TrayPanel {
                hwnd: tray_hwnd,
                open: false,
                closed_at: 0,
                items: Vec::new(),
                hover: None,
                pressed: None,
                cell: 40.0,
                pad: 8.0,
                cols: 1,
                w: 0,
                h: 0,
                x: 0,
                y: 0,
            },
        };
        DOCK.with(|c| *c.borrow_mut() = Some(dock));
        // Recibir los íconos reales de la bandeja (las apps los vuelven a registrar en un momento).
        notify::start(hwnd);

        taskbar::hide_native();
        with_dock(|d| {
            d.hook_taskbar();
            d.appbar_register();
            d.refresh_apps();
            d.apply_config();
            d.schedule_clock();
            // Primera vez con la opción activada: Windows toma el tema actual.
            if d.cfg.system_colors && d.cfg.theme != "system" && !crate::syscolor::applied() {
                d.push_system_colors();
            }
        });
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = RegisterShellHookWindow(hwnd);
        let mods = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_QUIT, mods, b'R' as u32);
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_PAUSE, mods, b'D' as u32);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        DOCK.with(|c| c.borrow_mut().take());
    }
    Ok(())
}
