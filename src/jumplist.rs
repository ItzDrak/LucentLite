//! Listas de saltos (jump lists): lo que Windows muestra con clic derecho en un botón de la barra.
//!
//! Se leen los mismos datos que usa Explorer: las tareas y categorías que publica la app
//! (`Recent\CustomDestinations\<hash>.customDestinations-ms`) y sus recientes o frecuentes (vía
//! `IApplicationDocumentLists`). Todo se hace al abrir el menú: no cuesta nada en reposo.

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::{IUnknown, Interface, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HWND, PROPERTYKEY, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeMedianCut,
};
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantClear, PropVariantToBoolean, PropVariantToStringAlloc,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IPersistStream, IStream, CLSCTX_INPROC_SERVER, STREAM_SEEK_CUR, STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::Common::{IObjectArray, ITEMIDLIST};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    ApplicationDocumentLists, IApplicationDocumentLists, ILFree, IShellItem, IShellItemImageFactory, IShellLinkW,
    SHCreateItemFromIDList, SHCreateItemFromParsingName, SHCreateMemStream, SHDefExtractIconW, SHGetIDListFromObject,
    SHLoadIndirectString, ShellExecuteExW, ADLT_FREQUENT, ADLT_RECENT, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW,
    SIGDN_NORMALDISPLAY, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON, SW_SHOWNORMAL};

use crate::apps::wide;

const PKEY_TITLE: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9), pid: 2 };
const PKEY_SEPARATOR: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 6 };
/// Cuántos recientes/frecuentes muestra Windows por defecto.
const DOC_ITEMS: u32 = 10;

enum Target {
    Link(IShellLinkW),
    Item(IShellItem),
}

pub struct Entry {
    pub title: String,
    pub icon: Option<HBITMAP>,
    target: Target,
}

pub struct Category {
    pub name: String,
    /// `None` es un separador.
    pub entries: Vec<Option<Entry>>,
}

#[derive(Default)]
pub struct JumpList {
    pub categories: Vec<Category>,
}

impl Drop for JumpList {
    fn drop(&mut self) {
        for e in self.categories.iter().flat_map(|c| c.entries.iter().flatten()) {
            if let Some(b) = e.icon {
                unsafe {
                    let _ = DeleteObject(b.into());
                }
            }
        }
    }
}

/// Lista de saltos de la app con este AppID (ver [`app_id`]).
pub fn load(id: Option<String>, icon_px: i32) -> JumpList {
    let Some(id) = id else { return JumpList::default() };
    let file = std::env::var_os("APPDATA").map(|a| {
        PathBuf::from(a)
            .join(r"Microsoft\Windows\Recent\CustomDestinations")
            .join(format!("{}.customDestinations-ms", hash(&id)))
    });
    let raws = file.and_then(|f| std::fs::read(f).ok()).map(|d| parse(&d));
    // Sin lista propia, Windows muestra los recientes. En las apps de la Store (AppID `paquete!app`) nunca muestra
    // recientes ni frecuentes, solo lo que publica la app (comprobado contra la barra de Windows con Configuración).
    let packaged = id.contains('!');
    let mut raws = raws.unwrap_or_else(|| vec![Raw::Known(2)]);
    if packaged {
        raws.retain(|r| !matches!(r, Raw::Known(_)));
    }

    let mut categories = Vec::new();
    let mut tasks = None;
    for raw in raws {
        match raw {
            Raw::Known(kind) => {
                let (list, name) = if kind == 1 { (ADLT_FREQUENT, "Frecuentes") } else { (ADLT_RECENT, "Recientes") };
                let entries = documents(&id, list).iter().filter_map(|o| entry(o, icon_px)).collect();
                categories.push(Category { name: name.into(), entries });
            }
            Raw::Custom(name, objs) => {
                let entries = objs.iter().filter_map(|o| entry(o, icon_px)).collect();
                categories.push(Category { name: indirect(&name), entries });
            }
            Raw::Tasks(objs) => {
                let entries = objs.iter().filter_map(|o| entry(o, icon_px)).collect();
                tasks = Some(Category { name: "Tareas".into(), entries });
            }
        }
    }
    // Como en Windows: las tareas van al final, justo encima del nombre de la app.
    categories.extend(tasks);
    categories.retain(|c| c.entries.iter().any(Option::is_some));
    JumpList { categories }
}

impl Entry {
    /// Abre el elemento como lo haría la barra de Windows.
    pub fn invoke(&self) {
        unsafe {
            match &self.target {
                Target::Link(link) => {
                    let mut args = [0u16; 2048];
                    let mut dir = [0u16; 520];
                    let _ = link.GetArguments(&mut args);
                    let _ = link.GetWorkingDirectory(&mut dir);
                    if let Ok(pidl) = link.GetIDList() {
                        if !pidl.is_null() {
                            exec(pidl, &args, &dir);
                            ILFree(Some(pidl));
                        }
                    }
                }
                Target::Item(item) => {
                    if let Ok(pidl) = SHGetIDListFromObject(item) {
                        exec(pidl, &[0], &[0]);
                        ILFree(Some(pidl));
                    }
                }
            }
        }
    }
}

unsafe fn exec(pidl: *mut ITEMIDLIST, args: &[u16], dir: &[u16]) {
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpIDList: pidl as *mut c_void,
        lpParameters: if args[0] == 0 { PCWSTR::null() } else { PCWSTR(args.as_ptr()) },
        lpDirectory: if dir[0] == 0 { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    let _ = ShellExecuteExW(&mut info);
}

// ------------------------------------------------------------------------------------------------ AppID

const CLSID_APP_RESOLVER: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
/// `IApplicationResolver` de Windows 8 en adelante (sin documentar, estable; lo usan Open-Shell y StartAllBack).
const IID_APP_RESOLVER: GUID = GUID::from_u128(0xde25675a_72de_44b4_9373_05170450c140);

type ForShortcut = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut PWSTR) -> HRESULT;
type ForWindow =
    unsafe extern "system" fn(*mut c_void, HWND, *mut PWSTR, *mut c_void, *mut c_void, *mut c_void) -> HRESULT;

/// El AppUserModelID con que Windows agrupa la app en la barra (explícito o calculado a partir de la ruta).
pub fn app_id(lnk: Option<&str>, window: Option<HWND>) -> Option<String> {
    unsafe {
        let unknown: IUnknown = CoCreateInstance(&CLSID_APP_RESOLVER, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut raw = std::ptr::null_mut();
        unknown.query(&IID_APP_RESOLVER, &mut raw).ok().ok()?;
        let _resolver = IUnknown::from_raw(raw); // lo libera al salir
        let vtable = *(raw as *const *const usize);
        let mut id = PWSTR::null();
        let mut hr = HRESULT(-1);
        if let Some(path) = lnk {
            let wpath = wide(path);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) {
                let f: ForShortcut = std::mem::transmute(*vtable.add(3));
                hr = f(raw, item.as_raw(), &mut id);
            }
        }
        if hr.is_err() {
            let h = window?;
            let null = std::ptr::null_mut();
            let f: ForWindow = std::mem::transmute(*vtable.add(5));
            hr = f(raw, h, &mut id, null, null, null);
        }
        if hr.is_err() || id.is_null() {
            return None;
        }
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const c_void));
        s.filter(|s| !s.is_empty())
    }
}

/// Nombre de la app como lo muestra Windows (el de la carpeta Aplicaciones: "Configuración", no "SystemSettings").
pub fn display_name(app_id: &str) -> Option<String> {
    unsafe {
        let path = wide(&format!("shell:AppsFolder\\{app_id}"));
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).ok()?;
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        s.filter(|s| !s.is_empty() && !s.contains('\\') && !s.contains('!'))
    }
}

/// Nombre del archivo de la lista: CRC-64 del AppID en mayúsculas (UTF-16), como lo calcula Windows.
fn hash(app_id: &str) -> String {
    let mut crc = u64::MAX;
    for unit in app_id.to_uppercase().encode_utf16() {
        for byte in unit.to_le_bytes() {
            crc ^= byte as u64;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0x92c6_4265_d321_39a4 } else { crc >> 1 };
            }
        }
    }
    format!("{crc:x}")
}

// ------------------------------------------------------------------------------------------------ archivo de la app

enum Raw {
    /// 1 = frecuentes, 2 = recientes.
    Known(u32),
    Custom(String, Vec<IUnknown>),
    Tasks(Vec<IUnknown>),
}

const FOOTER: u32 = 0xbabf_fbab;

fn u32_at(d: &[u8], p: &mut usize) -> Option<u32> {
    let v = u32::from_le_bytes(d.get(*p..*p + 4)?.try_into().ok()?);
    *p += 4;
    Some(v)
}

/// Formato `.customDestinations-ms` v2: encabezado, categorías (cada una con su pie `0xBABFFBAB`) y en cada
/// entrada un CLSID seguido del objeto serializado (`IPersistStream`), casi siempre un ShellLink.
fn parse(data: &[u8]) -> Vec<Raw> {
    let mut out = Vec::new();
    let Some(stream) = (unsafe { SHCreateMemStream(Some(data)) }) else { return out };
    let mut p = 0usize;
    if u32_at(data, &mut p) != Some(2) {
        return out;
    }
    let Some(count) = u32_at(data, &mut p) else { return out };
    p += 4;
    for _ in 0..count.min(64) {
        let raw = match u32_at(data, &mut p) {
            Some(0) => {
                let Some(len) = data.get(p..p + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { break };
                p += 2;
                let Some(bytes) = data.get(p..p + len * 2) else { break };
                let name: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                p += len * 2;
                let Some(n) = u32_at(data, &mut p) else { break };
                let Some(objs) = objects(data, &stream, &mut p, n) else { break };
                Raw::Custom(String::from_utf16_lossy(&name), objs)
            }
            Some(1) => {
                let Some(kind) = u32_at(data, &mut p) else { break };
                Raw::Known(kind)
            }
            Some(2) => {
                let Some(n) = u32_at(data, &mut p) else { break };
                let Some(objs) = objects(data, &stream, &mut p, n) else { break };
                Raw::Tasks(objs)
            }
            _ => break,
        };
        out.push(raw);
        if u32_at(data, &mut p) != Some(FOOTER) {
            break;
        }
    }
    out
}

fn objects(data: &[u8], stream: &IStream, p: &mut usize, n: u32) -> Option<Vec<IUnknown>> {
    let mut out = Vec::new();
    for _ in 0..n.min(100) {
        let b = data.get(*p..*p + 16)?;
        let clsid = GUID::from_values(
            u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            u16::from_le_bytes([b[4], b[5]]),
            u16::from_le_bytes([b[6], b[7]]),
            [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
        );
        *p += 16;
        unsafe {
            stream.Seek(*p as i64, STREAM_SEEK_SET, None).ok()?;
            let obj: IPersistStream = CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER).ok()?;
            obj.Load(stream).ok()?;
            let mut pos = 0u64;
            stream.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)).ok()?;
            *p = pos as usize;
            out.push(obj.cast().ok()?);
        }
    }
    Some(out)
}

fn documents(app_id: &str, list: windows::Win32::UI::Shell::APPDOCLISTTYPE) -> Vec<IUnknown> {
    unsafe {
        let Ok(lists) = CoCreateInstance::<_, IApplicationDocumentLists>(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER)
        else {
            return Vec::new();
        };
        let id = wide(app_id);
        if lists.SetAppID(PCWSTR(id.as_ptr())).is_err() {
            return Vec::new();
        }
        let Ok(array) = lists.GetList::<IObjectArray>(list, DOC_ITEMS) else { return Vec::new() };
        let n = array.GetCount().unwrap_or(0);
        (0..n).filter_map(|i| array.GetAt::<IUnknown>(i).ok()).collect()
    }
}

// ------------------------------------------------------------------------------------------------ entradas

/// `None` si no se puede mostrar; `Some(None)` si es un separador.
fn entry(obj: &IUnknown, icon_px: i32) -> Option<Option<Entry>> {
    unsafe {
        if let Ok(link) = obj.cast::<IShellLinkW>() {
            let store = link.cast::<IPropertyStore>().ok();
            if store.as_ref().and_then(|s| prop_bool(s, &PKEY_SEPARATOR)) == Some(true) {
                return Some(None);
            }
            let mut title = store.as_ref().and_then(|s| prop_string(s, &PKEY_TITLE)).map(|t| indirect(&t)).unwrap_or_default();
            if title.is_empty() {
                let mut buf = [0u16; 512];
                if link.GetDescription(&mut buf).is_ok() {
                    title = from_wide(&buf);
                }
            }
            if title.is_empty() {
                let mut buf = [0u16; 520];
                let _ = link.GetPath(&mut buf, std::ptr::null_mut(), 0);
                title = std::path::Path::new(&from_wide(&buf)).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            }
            if title.is_empty() {
                return None;
            }
            let icon = link_icon(&link, icon_px);
            return Some(Some(Entry { title, icon, target: Target::Link(link) }));
        }
        let item = obj.cast::<IShellItem>().ok()?;
        let name = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let title = name.to_string().unwrap_or_default();
        CoTaskMemFree(Some(name.0 as *const c_void));
        if title.is_empty() {
            return None;
        }
        let icon = image(&item, icon_px);
        Some(Some(Entry { title, icon, target: Target::Item(item) }))
    }
}

fn link_icon(link: &IShellLinkW, px: i32) -> Option<HBITMAP> {
    unsafe {
        let mut buf = [0u16; 520];
        let mut index = 0;
        let _ = link.GetIconLocation(&mut buf, &mut index);
        let path = expand_env(&from_wide(&buf));
        // El ícono que eligió la app (favicon de la página, ícono de incógnito…), con su índice.
        if !path.is_empty() {
            if let Some(b) = extract_icon(&path, index, px) {
                return Some(b);
            }
        }
        let pidl = link.GetIDList().ok().filter(|p| !p.is_null())?;
        let item = SHCreateItemFromIDList::<IShellItem>(pidl).ok();
        ILFree(Some(pidl));
        image(&item?, px)
    }
}

/// Ícono `index` de un .ico/.exe/.dll como bitmap de 32 bits con alfa (el formato que piden los menús).
fn extract_icon(path: &str, index: i32, px: i32) -> Option<HBITMAP> {
    unsafe {
        let wpath = wide(path);
        let mut icon = HICON::default();
        SHDefExtractIconW(PCWSTR(wpath.as_ptr()), index, 0, Some(&mut icon), None, px as u32).ok().ok()?;
        if icon.is_invalid() {
            return None;
        }
        let bmp = icon_to_bitmap(icon, px);
        let _ = DestroyIcon(icon);
        bmp
    }
}

fn icon_to_bitmap(icon: HICON, px: i32) -> Option<HBITMAP> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let source = wic.CreateBitmapFromHICON(icon).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&source, px as u32, px as u32, WICBitmapInterpolationModeFant).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)
            .ok()?;
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: px,
                biHeight: -px,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let len = (px * px * 4) as usize;
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, len);
        if conv.CopyPixels(std::ptr::null(), (px * 4) as u32, pixels).is_err() {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        Some(bmp)
    }
}

/// Ícono pequeño de un archivo (el .lnk o .exe de la app) para el menú.
pub fn file_image(path: &str, px: i32) -> Option<HBITMAP> {
    let wpath = wide(path);
    let item = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wpath.as_ptr()), None) }.ok()?;
    image(&item, px)
}

fn image(item: &IShellItem, px: i32) -> Option<HBITMAP> {
    unsafe { item.cast::<IShellItemImageFactory>().ok()?.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY).ok() }
}

fn prop_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let mut v = store.GetValue(key).ok()?;
        let s = PropVariantToStringAlloc(&v).ok();
        let _ = PropVariantClear(&mut v);
        let s = s?;
        let out = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const c_void));
        out.filter(|t| !t.is_empty())
    }
}

fn prop_bool(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<bool> {
    unsafe {
        let mut v = store.GetValue(key).ok()?;
        let b = PropVariantToBoolean(&v).ok().map(|b| b.as_bool());
        let _ = PropVariantClear(&mut v);
        b
    }
}

/// Textos de recursos (`@dll,-123` o `ms-resource:`) a texto legible.
fn indirect(s: &str) -> String {
    if !(s.starts_with('@') || s.starts_with("ms-resource:")) {
        return s.to_string();
    }
    let src = wide(s);
    let mut buf = [0u16; 512];
    match unsafe { SHLoadIndirectString(PCWSTR(src.as_ptr()), &mut buf, None) } {
        Ok(()) => from_wide(&buf),
        Err(_) => String::new(),
    }
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        let Some(len) = rest[start + 1..].find('%') else { break };
        out.push_str(&rest[..start]);
        let name = &rest[start + 1..start + 1 + len];
        match std::env::var(name) {
            Ok(v) => out.push_str(&v),
            Err(_) => out.push_str(&rest[start..start + len + 2]),
        }
        rest = &rest[start + len + 2..];
    }
    out.push_str(rest);
    out
}

fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    #[test]
    fn hash_matches_windows() {
        assert_eq!(super::hash("Microsoft.Windows.Explorer"), "f01b4d95cf55d32a");
        assert_eq!(super::hash("Chrome"), "5d696d521de238c3");
    }
}
