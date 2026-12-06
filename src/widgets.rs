//! Datos de los widgets que vienen de fuera del dock: música (eventos de Windows), uso de Claude y calendario.
//!
//! Cada fuente vive en su propio hilo que duerme casi siempre. Cuando algo cambia, guarda el estado y le avisa al
//! dock con un `WM_DATA`; el dock solo lee y redibuja.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_DATA: u32 = WM_APP + 10;
static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);

pub fn set_dock(hwnd: HWND) {
    DOCK_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
}

pub fn notify_public() {
    notify();
}

/// Cambió la red: el dock vuelve a leer el estado de red y batería.
pub const WM_SYSTEM: u32 = WM_APP + 12;

pub fn notify_system() {
    let h = DOCK_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_SYSTEM, WPARAM(0), LPARAM(0));
        }
    }
}

fn notify() {
    let h = DOCK_HWND.load(Ordering::SeqCst);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_DATA, WPARAM(0), LPARAM(0));
        }
    }
}

// ============================================================================================ tiempo

pub fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Días desde 1970-01-01 para una fecha civil (algoritmo de Howard Hinnant).
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn st_secs(st: &SYSTEMTIME) -> i64 {
    days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64) * 86400
        + st.wHour as i64 * 3600
        + st.wMinute as i64 * 60
        + st.wSecond as i64
}

/// Diferencia hora local - UTC, en segundos (redondeada a 15 min).
pub fn local_offset() -> i64 {
    let (local, utc) = unsafe { (GetLocalTime(), GetSystemTime()) };
    let diff = st_secs(&local) - st_secs(&utc);
    (diff as f64 / 900.0).round() as i64 * 900
}

/// "2026-12-06T22:00:00.123456+00:00" -> segundos Unix.
pub fn parse_iso8601(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |a: usize, n: usize| s.get(a..a + n)?.parse::<i64>().ok();
    let secs = days_from_civil(num(0, 4)?, num(5, 2)?, num(8, 2)?) * 86400 + num(11, 2)? * 3600 + num(14, 2)? * 60 + num(17, 2)?;
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = if rest.is_empty() || rest.starts_with('Z') {
        0
    } else {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let h = rest.get(1..3)?.parse::<i64>().ok()?;
        let m = rest.get(4..6).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        sign * (h * 3600 + m * 60)
    };
    Some(secs - offset)
}

/// "2h 0m", "1d 15h", "35m".
pub fn short_duration(secs: i64) -> String {
    let secs = secs.max(0);
    let (d, h, m) = (secs / 86400, (secs % 86400) / 3600, (secs % 3600) / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else {
        format!("{m}m")
    }
}

pub const DAYS_SHORT: [&str; 7] = ["DOM", "LUN", "MAR", "MIÉ", "JUE", "VIE", "SÁB"];
pub const DAYS: [&str; 7] = ["Domingo", "Lunes", "Martes", "Miércoles", "Jueves", "Viernes", "Sábado"];
pub const MONTHS: [&str; 12] = [
    "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre",
];

// ============================================================================================ música

#[derive(Clone, Default)]
pub struct MediaState {
    pub has_session: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    /// Nombre corto de la app que reproduce ("SPOTIFY").
    pub app: String,
    /// Ejecutable de la app (para traerla al frente), si se conoce.
    pub exe: String,
    /// Cambia cada vez que cambia la carátula.
    pub art_id: u64,
    /// Carátula: (ancho, alto, BGRA premultiplicado). [0] = 64 px, [1] = 12 px para el fondo borroso.
    pub art: Option<Arc<[(u32, u32, Vec<u8>); 2]>>,
}

pub enum MediaCmd {
    Refresh,
    Toggle,
    Next,
    Previous,
}

static MEDIA: Mutex<Option<MediaState>> = Mutex::new(None);
static MEDIA_TX: OnceLock<Mutex<Sender<MediaCmd>>> = OnceLock::new();

pub fn media() -> MediaState {
    MEDIA.lock().ok().and_then(|m| m.clone()).unwrap_or_default()
}

pub fn media_cmd(cmd: MediaCmd) {
    if let Some(tx) = MEDIA_TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(cmd);
        }
    }
}

fn app_name(aumid: &str) -> (String, String) {
    let lower = aumid.to_lowercase();
    if lower.ends_with(".exe") {
        let stem = aumid[..aumid.len() - 4].rsplit(['\\', '/']).next().unwrap_or(aumid);
        return (stem.to_uppercase(), lower.rsplit(['\\', '/']).next().unwrap_or(&lower).to_string());
    }
    if let Some(after) = aumid.split('!').nth(1) {
        let name = after.rsplit('.').next().unwrap_or(after);
        let name = name.trim_start_matches("Microsoft").trim_start_matches("Zune");
        return (if name.is_empty() { "MÚSICA".into() } else { name.to_uppercase() }, String::new());
    }
    if aumid.chars().all(|c| c.is_ascii_hexdigit()) && aumid.len() >= 12 {
        return ("FIREFOX".into(), "firefox.exe".into());
    }
    let first = aumid.split(['.', '_']).next().unwrap_or(aumid);
    (first.to_uppercase(), format!("{}.exe", first.to_lowercase()))
}

fn read_art(session_props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties, wic: &IWICImagingFactory) -> Option<Arc<[(u32, u32, Vec<u8>); 2]>> {
    let thumb = session_props.Thumbnail().ok()?;
    let stream = thumb.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()? as u32;
    if size == 0 || size > 16 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    reader.LoadAsync(size).ok()?.join().ok()?;
    let mut buf = vec![0u8; size as usize];
    reader.ReadBytes(&mut buf).ok()?;
    crate::gfx::decode_memory(wic, &buf, 64, 12).map(Arc::new)
}

pub fn start_media() {
    let (tx, rx) = channel::<MediaCmd>();
    let _ = MEDIA_TX.set(Mutex::new(tx.clone()));
    let _ = std::thread::Builder::new().name("media".into()).spawn(move || media_thread(tx, rx));
}

fn media_thread(tx: Sender<MediaCmd>, rx: Receiver<MediaCmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let Ok(wic) = (unsafe { CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }) else { return };
    let Ok(manager) = Manager::RequestAsync().and_then(|op| op.join()) else { return };

    let make_handler = |tx: &Sender<MediaCmd>| {
        let tx = Mutex::new(tx.clone());
        move || {
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(MediaCmd::Refresh);
            }
        }
    };
    let on_change = make_handler(&tx);
    let _ = manager.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        on_change();
        Ok(())
    }));
    let on_sessions = make_handler(&tx);
    let _ = manager.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        on_sessions();
        Ok(())
    }));

    let mut current: Option<(Session, HSTRING, i64, i64)> = None;
    let mut last_key = String::new();
    let mut art_id = 0u64;
    let mut art: Option<Arc<[(u32, u32, Vec<u8>); 2]>> = None;
    let _ = tx.send(MediaCmd::Refresh);

    while let Ok(cmd) = rx.recv() {
        match cmd {
            MediaCmd::Refresh => {
                // Juntar ráfagas de eventos en una sola lectura.
                std::thread::sleep(Duration::from_millis(60));
                while let Ok(MediaCmd::Refresh) = rx.try_recv() {}

                let session = manager.GetCurrentSession().ok();
                let id = session.as_ref().and_then(|s| s.SourceAppUserModelId().ok()).unwrap_or_default();
                let changed = match (&current, &session) {
                    (Some((_, old, _, _)), Some(_)) => *old != id,
                    (None, None) => false,
                    _ => true,
                };
                if changed {
                    if let Some((old, _, t1, t2)) = current.take() {
                        let _ = old.RemoveMediaPropertiesChanged(t1);
                        let _ = old.RemovePlaybackInfoChanged(t2);
                    }
                    if let Some(s) = &session {
                        let h1 = make_handler(&tx);
                        let h2 = make_handler(&tx);
                        let t1 = s
                            .MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                                h1();
                                Ok(())
                            }))
                            .unwrap_or_default();
                        let t2 = s
                            .PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                                h2();
                                Ok(())
                            }))
                            .unwrap_or_default();
                        current = Some((s.clone(), id.clone(), t1, t2));
                    }
                }

                let mut state = MediaState::default();
                if let Some(s) = &session {
                    state.has_session = true;
                    let (app, exe) = app_name(&id.to_string());
                    state.app = app;
                    state.exe = exe;
                    state.playing = s
                        .GetPlaybackInfo()
                        .and_then(|i| i.PlaybackStatus())
                        .map(|st| st == Status::Playing)
                        .unwrap_or(false);
                    if let Ok(props) = s.TryGetMediaPropertiesAsync().and_then(|op| op.join()) {
                        state.title = props.Title().map(|t| t.to_string()).unwrap_or_default();
                        state.artist = props.Artist().map(|t| t.to_string()).unwrap_or_default();
                        let key = format!("{}\u{1}{}\u{1}{}", id, state.title, state.artist);
                        if key != last_key {
                            last_key = key;
                            art = read_art(&props, &wic);
                            art_id += 1;
                        }
                    }
                    if state.title.is_empty() {
                        state.has_session = false;
                    }
                } else {
                    last_key.clear();
                    art = None;
                }
                state.art = art.clone();
                state.art_id = art_id;
                if let Ok(mut m) = MEDIA.lock() {
                    *m = Some(state);
                }
                notify();
            }
            MediaCmd::Toggle => {
                if let Some((s, ..)) = &current {
                    let _ = s.TryTogglePlayPauseAsync();
                }
            }
            MediaCmd::Next => {
                if let Some((s, ..)) = &current {
                    let _ = s.TrySkipNextAsync();
                }
            }
            MediaCmd::Previous => {
                if let Some((s, ..)) = &current {
                    let _ = s.TrySkipPreviousAsync();
                }
            }
        }
    }
}

// ============================================================================================ Claude

#[derive(Clone, PartialEq)]
pub enum ClaudeStatus {
    Loading,
    /// No hay sesión de Claude Code en esta PC.
    NoLogin,
    /// El token venció: Claude Code lo renueva solo la próxima vez que se use.
    Expired,
    Error(String),
    Ok,
}

#[derive(Clone)]
pub struct ClaudeState {
    pub status: ClaudeStatus,
    pub session_pct: f32,
    pub session_reset: Option<i64>,
    pub weekly_pct: f32,
    pub weekly_reset: Option<i64>,
}

impl Default for ClaudeState {
    fn default() -> Self {
        ClaudeState { status: ClaudeStatus::Loading, session_pct: 0.0, session_reset: None, weekly_pct: 0.0, weekly_reset: None }
    }
}

static CLAUDE: Mutex<Option<ClaudeState>> = Mutex::new(None);
static CLAUDE_TX: OnceLock<Mutex<Sender<()>>> = OnceLock::new();

pub fn claude() -> ClaudeState {
    CLAUDE.lock().ok().and_then(|c| c.clone()).unwrap_or_default()
}

/// Pide una actualización ya (clic en el widget).
pub fn claude_refresh() {
    if let Some(tx) = CLAUDE_TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(());
        }
    }
}

pub fn start_claude() {
    let (tx, rx) = channel::<()>();
    let _ = CLAUDE_TX.set(Mutex::new(tx));
    let _ = std::thread::Builder::new().name("claude".into()).spawn(move || loop {
        let state = fetch_claude();
        let wait = match state.status {
            ClaudeStatus::Ok | ClaudeStatus::Error(_) => Duration::from_secs(300),
            // Sin token válido no se usa la red: solo se vuelve a mirar el archivo cada minuto.
            _ => Duration::from_secs(60),
        };
        if let Ok(mut c) = CLAUDE.lock() {
            *c = Some(state);
        }
        notify();
        let _ = rx.recv_timeout(wait);
        while rx.try_recv().is_ok() {}
    });
}

/// Lee el token de Claude Code (solo lectura: nunca lo renueva ni lo escribe) y consulta el uso.
fn fetch_claude() -> ClaudeState {
    let mut st = ClaudeState::default();
    let Some(home) = std::env::var_os("USERPROFILE") else {
        st.status = ClaudeStatus::NoLogin;
        return st;
    };
    let path = std::path::PathBuf::from(home).join(".claude").join(".credentials.json");
    let creds: Option<serde_json::Value> = std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok());
    let Some(creds) = creds else {
        st.status = ClaudeStatus::NoLogin;
        return st;
    };
    let Some(token) = creds.pointer("/claudeAiOauth/accessToken").and_then(|v| v.as_str()) else {
        st.status = ClaudeStatus::NoLogin;
        return st;
    };
    let expires_ms = creds.pointer("/claudeAiOauth/expiresAt").and_then(|v| v.as_i64()).unwrap_or(i64::MAX);
    if expires_ms / 1000 <= now_unix() + 30 {
        st.status = ClaudeStatus::Expired;
        return st;
    }
    let headers = format!(
        "Authorization: Bearer {token}\r\nanthropic-beta: oauth-2025-04-20\r\nAccept: application/json\r\nContent-Type: application/json"
    );
    match crate::net::get("https://api.anthropic.com/api/oauth/usage", &headers) {
        Some((200, body)) => {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(&body) else {
                st.status = ClaudeStatus::Error("Respuesta inválida".into());
                return st;
            };
            let tier = |key: &str| -> (f32, Option<i64>) {
                let t = v.get(key);
                let pct = t.and_then(|t| t.get("utilization")).and_then(|u| u.as_f64()).unwrap_or(0.0) as f32;
                let reset = t.and_then(|t| t.get("resets_at")).and_then(|r| r.as_str()).and_then(parse_iso8601);
                (pct, reset)
            };
            (st.session_pct, st.session_reset) = tier("five_hour");
            (st.weekly_pct, st.weekly_reset) = tier("seven_day");
            st.status = ClaudeStatus::Ok;
        }
        Some((401, _)) | Some((403, _)) => st.status = ClaudeStatus::Expired,
        Some((code, _)) => st.status = ClaudeStatus::Error(format!("Error {code}")),
        None => st.status = ClaudeStatus::Error("Sin conexión".into()),
    }
    st
}

// ============================================================================================ calendario

#[derive(Clone, Default)]
pub struct CalEvent {
    pub title: String,
    /// Inicio y fin en "segundos locales" (hora local tratada como UTC).
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
}

static CALENDAR: Mutex<Option<Vec<CalEvent>>> = Mutex::new(None);
static CAL_TX: OnceLock<Mutex<Sender<String>>> = OnceLock::new();

/// Próximo evento (en curso o que empieza en las próximas 48 h), si hay calendario configurado.
pub fn next_event() -> Option<CalEvent> {
    let now = now_unix() + local_offset();
    let events = CALENDAR.lock().ok()?.clone()?;
    events
        .into_iter()
        .filter(|e| e.end > now && e.start < now + 2 * 86400)
        .min_by_key(|e| (e.all_day, e.start))
}

pub fn calendar_url(url: &str) {
    if let Some(tx) = CAL_TX.get() {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(url.to_string());
        }
    }
}

pub fn start_calendar(url: String) {
    let (tx, rx) = channel::<String>();
    let _ = CAL_TX.set(Mutex::new(tx));
    let _ = std::thread::Builder::new().name("calendar".into()).spawn(move || {
        let mut url = url;
        loop {
            let events = if url.trim().is_empty() {
                None
            } else {
                crate::net::get(url.trim(), "").filter(|(c, _)| *c == 200).map(|(_, b)| parse_ics(&String::from_utf8_lossy(&b)))
            };
            if let Ok(mut c) = CALENDAR.lock() {
                *c = events;
            }
            notify();
            let wait = if url.trim().is_empty() { Duration::from_secs(24 * 3600) } else { Duration::from_secs(900) };
            if let Ok(new_url) = rx.recv_timeout(wait) {
                url = new_url;
            }
        }
    });
}

/// "20261206T141000Z" / "20261206T141000" / "20261206" -> segundos locales.
fn ics_time(value: &str, params: &str, offset: i64) -> Option<(i64, bool)> {
    let v = value.trim();
    let num = |a: usize, n: usize| v.get(a..a + n)?.parse::<i64>().ok();
    let day = days_from_civil(num(0, 4)?, num(4, 2)?, num(6, 2)?) * 86400;
    if v.len() == 8 || params.contains("VALUE=DATE") && !v.contains('T') {
        return Some((day, true));
    }
    let secs = day + num(9, 2)? * 3600 + num(11, 2)? * 60 + num(13, 2).unwrap_or(0);
    Some((if v.ends_with('Z') { secs + offset } else { secs }, false))
}

fn parse_ics(text: &str) -> Vec<CalEvent> {
    let offset = local_offset();
    // Las líneas que empiezan con espacio continúan la anterior.
    let mut lines: Vec<String> = Vec::new();
    for raw in text.lines() {
        if (raw.starts_with(' ') || raw.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().push_str(&raw[1..]);
        } else {
            lines.push(raw.to_string());
        }
    }
    let mut events = Vec::new();
    let mut cur: Option<CalEvent> = None;
    let mut has_end = false;
    for line in lines {
        if line == "BEGIN:VEVENT" {
            cur = Some(CalEvent::default());
            has_end = false;
            continue;
        }
        if line == "END:VEVENT" {
            if let Some(mut e) = cur.take() {
                if e.start > 0 {
                    if !has_end {
                        e.end = e.start + if e.all_day { 86400 } else { 3600 };
                    }
                    events.push(e);
                }
            }
            continue;
        }
        let Some(e) = cur.as_mut() else { continue };
        let Some((key, value)) = line.split_once(':') else { continue };
        let (name, params) = key.split_once(';').unwrap_or((key, ""));
        match name {
            "SUMMARY" => e.title = value.replace("\\,", ",").replace("\\;", ";").replace("\\n", " "),
            "DTSTART" => {
                if let Some((t, all_day)) = ics_time(value, params, offset) {
                    e.start = t;
                    e.all_day = all_day;
                }
            }
            "DTEND" => {
                if let Some((t, _)) = ics_time(value, params, offset) {
                    e.end = t;
                    has_end = true;
                }
            }
            _ => {}
        }
    }
    events
}
