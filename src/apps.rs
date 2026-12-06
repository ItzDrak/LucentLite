//! Apps ancladas (los .lnk que Windows guarda para la barra de tareas) y ventanas abiertas.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_BINARY};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Controls::IImageList;
use windows::Win32::UI::Shell::{
    ILFree, IShellItem, IShellLinkW, SHCreateItemFromIDList, SHCreateItemFromParsingName, SHGetFileInfoW,
    SHGetIDListFromObject, SHGetImageList, ShellExecuteW, ShellLink, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX,
    SHIL_EXTRALARGE, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetClassLongPtrW, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowTextLengthW,GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    PostMessageW, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, CopyIcon, GCLP_HICON, GWL_EXSTYLE,
    GW_OWNER, HICON, ICON_BIG, SMTO_ABORTIFHUNG, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, WM_CLOSE, WM_GETICON,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

#[derive(Clone)]
pub struct Pinned {
    /// El .lnk anclado, o `shell:AppsFolder\<AppID>` para las apps de la Store.
    pub lnk: PathBuf,
    /// Ejecutable al que apunta, en minúsculas (None para apps de la Store y accesos sin .exe).
    pub target: Option<String>,
    pub name: String,
    /// AppID conocido de antemano (apps de la Store).
    pub app_id: Option<String>,
}

/// Lo último que se leyó, para no rehacer el trabajo si las anclas no cambiaron.
#[derive(Default)]
pub struct PinCache {
    blob: Vec<u8>,
    list: Vec<Pinned>,
    targets: HashMap<PathBuf, Option<String>>,
}

fn pinned_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"))
}

/// Apps ancladas, en el mismo orden que la barra de Windows e incluidas las de la Store (Terminal, WhatsApp…).
/// Windows las guarda en `Explorer\Taskband\Favorites`: una lista de `[0x00][tamaño u32][ITEMIDLIST]`
/// terminada en `0xFF`. Si no se puede leer, se usa la carpeta de accesos anclados.
pub fn read_pinned(cache: &mut PinCache) -> Vec<Pinned> {
    let blob = favorites_blob().unwrap_or_default();
    if !blob.is_empty() && blob == cache.blob {
        return cache.list.clone();
    }
    let list = parse_favorites(&blob, &mut cache.targets)
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| read_pinned_folder(&mut cache.targets));
    cache.blob = blob;
    cache.list = list.clone();
    list
}

fn favorites_blob() -> Option<Vec<u8>> {
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband");
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_CURRENT_USER, PCWSTR(subkey.as_ptr()), w!("Favorites"), RRF_RT_REG_BINARY, None, None, Some(&mut size))
            .ok()
            .ok()?;
        let mut buf = vec![0u8; size as usize];
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            w!("Favorites"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
        .ok()
        .ok()?;
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn parse_favorites(blob: &[u8], targets: &mut HashMap<PathBuf, Option<String>>) -> Option<Vec<Pinned>> {
    let mut out = Vec::new();
    let mut p = 0usize;
    while p < blob.len() && blob[p] != 0xff {
        let size = u32::from_le_bytes(blob.get(p + 1..p + 5)?.try_into().ok()?) as usize;
        let idl = blob.get(p + 5..p + 5 + size)?;
        // Copia propia, con el terminador de la lista garantizado.
        let mut idl = idl.to_vec();
        idl.extend_from_slice(&[0, 0]);
        if let Some(pin) = pinned_from_idlist(&idl, targets) {
            out.push(pin);
        }
        p += 5 + size;
    }
    Some(out)
}

fn pinned_from_idlist(idl: &[u8], targets: &mut HashMap<PathBuf, Option<String>>) -> Option<Pinned> {
    unsafe {
        let item: IShellItem = SHCreateItemFromIDList(idl.as_ptr() as *const ITEMIDLIST).ok()?;
        let take = |sigdn| {
            item.GetDisplayName(sigdn).ok().map(|s| {
                let text = s.to_string().unwrap_or_default();
                CoTaskMemFree(Some(s.0 as *const _));
                text
            })
        };
        let name = take(SIGDN_NORMALDISPLAY).unwrap_or_default();
        if let Some(path) = take(SIGDN_FILESYSPATH).filter(|p| !p.is_empty()) {
            // App de escritorio: el .lnk de la carpeta de anclados.
            let lnk = PathBuf::from(path);
            let target = targets.entry(lnk.clone()).or_insert_with(|| resolve_lnk(&lnk)).clone();
            let name = lnk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or(name);
            return Some(Pinned { lnk, target, name, app_id: None });
        }
        // App de la Store: el elemento de la carpeta Aplicaciones, cuyo nombre de análisis es el AppID.
        let id = take(SIGDN_PARENTRELATIVEPARSING).filter(|id| id.contains('!'))?;
        Some(Pinned { lnk: PathBuf::from(format!("shell:AppsFolder\\{id}")), target: None, name, app_id: Some(id) })
    }
}

/// Alternativa: los .lnk de la carpeta de anclados, en el orden en que se anclaron.
fn read_pinned_folder(cache: &mut HashMap<PathBuf, Option<String>>) -> Vec<Pinned> {
    let Some(dir) = pinned_dir() else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .map(|e| {
            let created = e.metadata().and_then(|m| m.created()).unwrap_or(std::time::UNIX_EPOCH);
            (e.path(), created)
        })
        .collect();
    files.sort_by_key(|(_, t)| *t);
    files
        .into_iter()
        .map(|(lnk, _)| {
            let target = cache.entry(lnk.clone()).or_insert_with(|| resolve_lnk(&lnk)).clone();
            let name = lnk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            Pinned { lnk, target, name, app_id: None }
        })
        .collect()
}

fn resolve_lnk(path: &Path) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        let wpath = wide_path(path);
        file.Load(PCWSTR(wpath.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len]).to_lowercase())
    }
}

fn process_path(pid: u32) -> Option<String> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let res = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        res.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
    }
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Mismas reglas que usa la barra de Windows para decidir si una ventana tiene botón.
fn is_task_window(hwnd: HWND, own: HWND) -> bool {
    unsafe {
        if hwnd == own || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let app_window = ex & WS_EX_APPWINDOW.0 != 0;
        if !app_window {
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
                return false;
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
        if cloaked != 0 {
            return false;
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        !matches!(class_name(hwnd).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    }
}

unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
    let list = &mut *(lparam.0 as *mut Vec<HWND>);
    list.push(hwnd);
    true.into()
}

/// Para apps de la Store: el proceso real está en la ventana hija `Windows.UI.Core.CoreWindow`.
fn uwp_exe(frame: HWND, frame_pid: u32) -> Option<String> {
    let mut children: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(frame), Some(collect), LPARAM(&mut children as *mut _ as isize));
    }
    children.into_iter().find_map(|child| {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(child, Some(&mut pid)) };
        if pid != frame_pid && class_name(child) == "Windows.UI.Core.CoreWindow" {
            process_path(pid)
        } else {
            None
        }
    })
}

fn window_exe(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let path = process_path(pid)?;
    if path.ends_with("\\applicationframehost.exe") {
        return Some(uwp_exe(hwnd, pid).unwrap_or(path));
    }
    Some(path)
}

/// Ventanas con botón en la barra, con su ejecutable. `cache` evita resolver dos veces la misma ventana
/// (una app de la Store minimizada pierde su ventana hija y si no cambiaría de grupo).
pub fn task_windows(own: HWND, cache: &mut HashMap<isize, String>) -> Vec<(HWND, String)> {
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
    }
    let wins: Vec<(HWND, String)> = all
        .into_iter()
        .filter(|&h| is_task_window(h, own))
        .filter_map(|h| {
            let key = h.0 as isize;
            if let Some(exe) = cache.get(&key) {
                if !exe.ends_with("\\applicationframehost.exe") {
                    return Some((h, exe.clone()));
                }
            }
            let exe = window_exe(h)?;
            cache.insert(key, exe.clone());
            Some((h, exe))
        })
        .collect();
    cache.retain(|k, _| wins.iter().any(|(h, _)| h.0 as isize == *k));
    wins
}

/// Ícono de 48 px de un archivo (.lnk o .exe) o de una app de la Store (`shell:AppsFolder\…`), desde la lista
/// de imágenes del sistema.
pub fn file_icon(path: &str) -> Option<HICON> {
    unsafe {
        let wpath = wide(path);
        let mut info = SHFILEINFOW::default();
        let size = std::mem::size_of::<SHFILEINFOW>() as u32;
        let ok = if path.starts_with("shell:") {
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wpath.as_ptr()), None).ok()?;
            let pidl = SHGetIDListFromObject(&item).ok()?;
            let r = SHGetFileInfoW(PCWSTR(pidl as *const u16), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, SHGFI_SYSICONINDEX | SHGFI_PIDL);
            ILFree(Some(pidl));
            r
        } else {
            SHGetFileInfoW(PCWSTR(wpath.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), size, SHGFI_SYSICONINDEX)
        };
        if ok == 0 {
            return None;
        }
        let list: IImageList = SHGetImageList(SHIL_EXTRALARGE as i32).ok()?;
        list.GetIcon(info.iIcon, 1 /* ILD_TRANSPARENT */).ok()
    }
}

/// Ícono que la propia ventana declara (alternativa cuando el ejecutable no tiene).
pub fn window_icon(hwnd: HWND) -> Option<HICON> {
    unsafe {
        let mut result = 0usize;
        let _ = SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 100, Some(&mut result));
        let mut icon = HICON(result as *mut _);
        if icon.is_invalid() {
            icon = HICON(GetClassLongPtrW(hwnd, GCLP_HICON) as *mut _);
        }
        if icon.is_invalid() {
            return None;
        }
        // La ventana es dueña de su ícono: trabajar con una copia propia.
        CopyIcon(icon).ok()
    }
}

pub fn launch(path: &str) {
    let wpath = wide(path);
    unsafe {
        ShellExecuteW(None, w!("open"), PCWSTR(wpath.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

pub fn minimize(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

pub fn close(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

pub fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}
