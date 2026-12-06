//! GET por HTTPS con WinHTTP (incluido en Windows): sin dependencias extra ni TLS propio.

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_INTERNET_SCHEME_HTTPS, URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::apps::wide;

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// Devuelve (código HTTP, cuerpo). `headers`: líneas "Nombre: valor" separadas por "\r\n".
pub fn get(url: &str, headers: &str) -> Option<(u32, Vec<u8>)> {
    unsafe {
        let wurl = wide(url);
        let mut host = [0u16; 256];
        let mut path = [0u16; 2048];
        let mut extra = [0u16; 2048];
        let mut parts = URL_COMPONENTS {
            dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
            lpszHostName: windows::core::PWSTR(host.as_mut_ptr()),
            dwHostNameLength: host.len() as u32,
            lpszUrlPath: windows::core::PWSTR(path.as_mut_ptr()),
            dwUrlPathLength: path.len() as u32,
            lpszExtraInfo: windows::core::PWSTR(extra.as_mut_ptr()),
            dwExtraInfoLength: extra.len() as u32,
            ..Default::default()
        };
        WinHttpCrackUrl(&wurl[..wurl.len() - 1], 0, &mut parts).ok()?;
        let host_s = String::from_utf16_lossy(&host[..parts.dwHostNameLength as usize]);
        let mut path_s = String::from_utf16_lossy(&path[..parts.dwUrlPathLength as usize]);
        path_s.push_str(&String::from_utf16_lossy(&extra[..parts.dwExtraInfoLength as usize]));
        let secure = parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;

        let agent = wide("LucentLite/0.2");
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return None;
        }
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 15_000);
        let whost = wide(&host_s);
        let conn = Handle(WinHttpConnect(session.0, PCWSTR(whost.as_ptr()), parts.nPort, 0));
        if conn.0.is_null() {
            return None;
        }
        let wpath = wide(&path_s);
        let verb = wide("GET");
        let req = Handle(WinHttpOpenRequest(
            conn.0,
            PCWSTR(verb.as_ptr()),
            PCWSTR(wpath.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if secure { WINHTTP_FLAG_SECURE } else { Default::default() },
        ));
        if req.0.is_null() {
            return None;
        }
        let wheaders: Vec<u16> = headers.encode_utf16().collect();
        WinHttpSendRequest(req.0, if wheaders.is_empty() { None } else { Some(&wheaders) }, None, 0, 0, 0).ok()?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).ok()?;

        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()?;

        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() || avail == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + avail as usize, 0);
            let mut read = 0u32;
            if WinHttpReadData(req.0, body[start..].as_mut_ptr() as *mut _, avail, &mut read).is_err() {
                break;
            }
            body.truncate(start + read as usize);
            if body.len() > 8 * 1024 * 1024 {
                break;
            }
        }
        Some((status, body))
    }
}
