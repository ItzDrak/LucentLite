//! Vista previa de las ventanas de una app al pasar el mouse por su ícono, como la barra de Windows: miniaturas en
//! vivo (las compone DWM, no se capturan), clic para ir a la ventana, ✕ o clic medio para cerrarla.

use super::*;

use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY,
    DWM_TNP_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, IsIconic, IsWindow, WM_MBUTTONUP};

pub(super) const TIMER_PREVIEW_SHOW: usize = 5;
pub(super) const TIMER_PREVIEW_HIDE: usize = 6;

#[derive(Default)]
pub(super) struct Preview {
    pub hwnd: HWND,
    /// App que se está mostrando (su clave); `None` = cerrada.
    pub key: Option<String>,
    pub wins: Vec<HWND>,
    pub titles: Vec<String>,
    pub thumbs: Vec<Option<isize>>,
    /// Celda de cada ventana y zona de su miniatura (coordenadas de la vista previa).
    pub cells: Vec<RECT>,
    pub areas: Vec<RECT>,
    pub hover: Option<usize>,
    pub hover_close: bool,
    pub tracking: bool,
    pub w: i32,
    pub h: i32,
    pub x: i32,
    pub y: i32,
}

pub(super) fn create_window() -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = w!("LucentLitePreview");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(preview_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("LucentLite Preview"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    match with_dock(|d| d.handle_preview(msg, wparam, lparam)).flatten() {
        Some(r) => r,
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn contains(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn window_title(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

impl Dock {
    fn preview_app(&self) -> Option<usize> {
        match self.hover {
            Some(Action::App(i)) if self.cfg.previews && self.apps.get(i).is_some_and(|a| !a.windows.is_empty()) => Some(i),
            _ => None,
        }
    }

    /// El mouse cambió de ícono en el dock (o salió de él).
    pub(super) fn preview_hover_changed(&mut self) {
        unsafe {
            match self.preview_app() {
                Some(i) => {
                    let _ = KillTimer(Some(self.hwnd), TIMER_PREVIEW_HIDE);
                    if self.preview.key.is_some() {
                        self.show_preview(i);
                    } else if self.pressed.is_none() {
                        SetTimer(Some(self.hwnd), TIMER_PREVIEW_SHOW, 400, None);
                    }
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), TIMER_PREVIEW_SHOW);
                    if self.preview.key.is_some() {
                        SetTimer(Some(self.hwnd), TIMER_PREVIEW_HIDE, 300, None);
                    }
                }
            }
        }
    }

    pub(super) fn preview_timer(&mut self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
        if id == TIMER_PREVIEW_SHOW {
            if let Some(i) = self.preview_app() {
                if self.pressed.is_none() {
                    self.show_preview(i);
                }
            }
            return;
        }
        // Se esconde solo si el mouse no está ni en la vista previa ni en un ícono con ventanas.
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let p = &self.preview;
        let over = contains(&RECT { left: p.x, top: p.y, right: p.x + p.w, bottom: p.y + p.h }, pt.x, pt.y);
        if !over && self.preview_app().is_none() {
            self.hide_preview();
        }
    }

    fn clear_thumbs(&mut self) {
        for t in self.preview.thumbs.drain(..).flatten() {
            unsafe {
                let _ = DwmUnregisterThumbnail(t);
            }
        }
    }

    pub(super) fn hide_preview(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_PREVIEW_SHOW);
            let _ = KillTimer(Some(self.hwnd), TIMER_PREVIEW_HIDE);
        }
        if self.preview.key.take().is_none() {
            return;
        }
        self.clear_thumbs();
        self.preview.hover = None;
        unsafe {
            let _ = ShowWindow(self.preview.hwnd, SW_HIDE);
        }
    }

    /// Arma la vista previa de la app `i` encima de su ícono.
    pub(super) fn show_preview(&mut self, i: usize) {
        let Some(app) = self.apps.get(i) else { return };
        let wins: Vec<HWND> = app.windows.iter().copied().filter(|&h| unsafe { IsWindow(Some(h)).as_bool() }).collect();
        if wins.is_empty() {
            self.hide_preview();
            return;
        }
        let key = app.key.clone();
        let Some(anchor) = self.rect_of(Action::App(i)).map(|r| self.screen_rect(r)) else { return };
        self.show_tip(None, String::new(), RECT::default());
        self.clear_thumbs();

        let s = self.scale;
        let (pad, title_h, gap, outer) = (8.0 * s, 30.0 * s, 6.0 * s, 6.0 * s);
        let (mut tw, mut th) = (210.0 * s, 124.0 * s);
        let min_cell = 150.0 * s;

        // Miniaturas registradas primero: hace falta el tamaño de cada ventana para la proporción.
        let thumbs: Vec<Option<isize>> = wins
            .iter()
            .map(|&h| unsafe { DwmRegisterThumbnail(self.preview.hwnd, h).ok() })
            .collect();
        let ratio: Vec<f32> = thumbs
            .iter()
            .zip(&wins)
            .map(|(t, &h)| {
                let iconic = unsafe { IsIconic(h).as_bool() };
                match t.filter(|_| !iconic).and_then(|t| unsafe { DwmQueryThumbnailSourceSize(t).ok() }) {
                    Some(sz) if sz.cx > 0 && sz.cy > 0 => sz.cx as f32 / sz.cy as f32,
                    _ => 16.0 / 10.0,
                }
            })
            .collect();

        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let monitor = MonitorFromPoint(POINT { x: anchor.left, y: anchor.top }, MONITOR_DEFAULTTOPRIMARY);
            let _ = GetMonitorInfoW(monitor, &mut info);
        }
        let mon = info.rcMonitor;
        let max_w = (mon.right - mon.left) as f32 - 24.0 * s;
        let widths = |tw: f32, th: f32| -> Vec<f32> {
            ratio.iter().map(|r| (th * r).min(tw).max(min_cell - 2.0 * pad) + 2.0 * pad).collect()
        };
        let mut cw = widths(tw, th);
        let total = |cw: &Vec<f32>| cw.iter().sum::<f32>() + gap * (cw.len() as f32 - 1.0) + 2.0 * outer;
        if total(&cw) > max_w {
            let k = (max_w / total(&cw)).max(0.3);
            tw *= k;
            th *= k;
            cw = widths(tw, th).into_iter().map(|w| w.min(max_w / cw.len() as f32)).collect();
        }
        let w = total(&cw).ceil() as i32;
        let h = (outer * 2.0 + title_h + th + pad).ceil() as i32;

        let mut cells = Vec::new();
        let mut areas = Vec::new();
        let mut x = outer;
        for (n, &cwi) in cw.iter().enumerate() {
            let cell = RECT {
                left: x as i32,
                top: outer as i32,
                right: (x + cwi) as i32,
                bottom: (outer + title_h + th + pad) as i32,
            };
            let area = RECT { left: cell.left + pad as i32, top: cell.top + title_h as i32, right: cell.right - pad as i32, bottom: cell.bottom - pad as i32 };
            // Miniatura centrada en su zona, con la proporción de la ventana.
            let (aw, ah) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
            let (mut fw, mut fh) = (aw, aw / ratio[n]);
            if fh > ah {
                fh = ah;
                fw = ah * ratio[n];
            }
            let dest = RECT {
                left: area.left + ((aw - fw) / 2.0) as i32,
                top: area.top + ((ah - fh) / 2.0) as i32,
                right: area.left + ((aw + fw) / 2.0) as i32,
                bottom: area.top + ((ah + fh) / 2.0) as i32,
            };
            let iconic = unsafe { IsIconic(wins[n]).as_bool() };
            if let Some(t) = thumbs[n] {
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
                    rcDestination: dest,
                    opacity: 255,
                    // Minimizada: DWM no tiene imagen, se dibuja el ícono de la app en su lugar.
                    fVisible: (!iconic).into(),
                    fSourceClientAreaOnly: false.into(),
                    ..Default::default()
                };
                unsafe {
                    let _ = DwmUpdateThumbnailProperties(t, &props);
                }
            }
            cells.push(cell);
            areas.push(area);
            x += cwi + gap;
        }

        let cx = (anchor.left + anchor.right) / 2;
        let px = (cx - w / 2).clamp(mon.left + 8, (mon.right - 8 - w).max(mon.left + 8));
        let py = self.y - h - (8.0 * s) as i32;
        let titles = wins.iter().map(|&h| window_title(h)).collect();
        self.preview = Preview {
            hwnd: self.preview.hwnd,
            key: Some(key),
            wins,
            titles,
            thumbs,
            cells,
            areas,
            hover: None,
            hover_close: false,
            tracking: self.preview.tracking,
            w,
            h,
            x: px,
            y: py,
        };
        unsafe {
            let hwnd = self.preview.hwnd;
            let dark: i32 = if self.theme.light { 0 } else { 1 };
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, 4);
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), px, py, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    /// Tras actualizar la lista de apps: la vista previa sigue a su app (ventanas nuevas o cerradas).
    pub(super) fn preview_sync(&mut self) {
        let Some(key) = self.preview.key.clone() else { return };
        match self.apps.iter().position(|a| a.key == key) {
            Some(i) if !self.apps[i].windows.is_empty() => {
                if self.apps[i].windows != self.preview.wins {
                    self.show_preview(i);
                }
            }
            _ => self.hide_preview(),
        }
    }

    fn preview_close_rect(&self, cell: &RECT) -> RECT {
        let s = self.scale;
        let size = (26.0 * s) as i32;
        let m = (2.0 * s) as i32;
        RECT { left: cell.right - size - m, top: cell.top + m, right: cell.right - m, bottom: cell.top + m + size }
    }

    fn paint_preview(&mut self) {
        let p = &self.preview;
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(p.hwnd, &mut ps);
            let rc = RECT { left: 0, top: 0, right: p.w, bottom: p.h };
            let params = BP_PAINTPARAMS {
                cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
                dwFlags: BPPF_ERASE,
                prcExclude: std::ptr::null_mut(),
                pBlendFunction: std::ptr::null_mut(),
            };
            let mut mem = HDC::default();
            let buffer = BeginBufferedPaint(hdc, &rc, BPBF_TOPDOWNDIB, Some(&params), &mut mem);
            if buffer != 0 {
                if let (Some(f), true) = (self.fonts.as_ref(), self.gfx.bind(mem, &rc).is_ok()) {
                    let t = self.theme;
                    let s = self.scale;
                    let g = &self.gfx;
                    g.rt.BeginDraw();
                    g.rt.Clear(Some(&Color { a: 1.0, ..t.menu }));
                    let icon = self.apps.iter().find(|a| Some(&a.key) == p.key.as_ref()).and_then(|a| self.icons.get(&a.path)).and_then(|b| b.as_ref());
                    for (n, cell) in p.cells.iter().enumerate() {
                        let c = rect(cell.left as f32, cell.top as f32, cell.right as f32, cell.bottom as f32);
                        let hovered = p.hover == Some(n);
                        if hovered {
                            g.fill_round(c, 6.0 * s, t.card_hover);
                        }
                        let ix = c.left + 8.0 * s;
                        let iy = c.top + 7.0 * s;
                        if let Some(b) = icon {
                            g.bitmap(b, rect(ix, iy, ix + 16.0 * s, iy + 16.0 * s), 1.0);
                        }
                        let right = if hovered { c.right - 32.0 * s } else { c.right - 8.0 * s };
                        g.text(&p.titles[n], &f.sub, rect(ix + 22.0 * s, c.top, right, c.top + 30.0 * s), t.text);
                        if hovered {
                            let x = self.preview_close_rect(cell);
                            let xr = rect(x.left as f32, x.top as f32, x.right as f32, x.bottom as f32);
                            if p.hover_close {
                                g.fill_round(xr, 4.0 * s, rgba(0xc42b1c, 1.0));
                            }
                            let ink = if p.hover_close { rgba(0xffffff, 1.0) } else { t.text };
                            g.text("\u{E8BB}", &f.icon_small, xr, ink);
                        }
                        let a = &p.areas[n];
                        if IsIconic(p.wins[n]).as_bool() || p.thumbs[n].is_none() {
                            let ar = rect(a.left as f32, a.top as f32, a.right as f32, a.bottom as f32);
                            g.fill_round(ar, 4.0 * s, t.card);
                            if let Some(b) = icon {
                                let (mx, my) = ((ar.left + ar.right) / 2.0, (ar.top + ar.bottom) / 2.0);
                                let half = 20.0 * s;
                                g.bitmap(b, rect(mx - half, my - half, mx + half, my + half), 1.0);
                            }
                        }
                    }
                    if g.rt.EndDraw(None, None).is_err() {
                        let _ = self.gfx.reset();
                        self.icons.clear();
                        self.schedule_refresh();
                    }
                }
                let _ = EndBufferedPaint(buffer, true);
            }
            let _ = EndPaint(self.preview.hwnd, &ps);
        }
    }

    pub(super) fn handle_preview(&mut self, msg: u32, _wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let (x, y) = (loword(lparam), hiword(lparam));
        match msg {
            WM_PAINT => {
                self.paint_preview();
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_MOUSEMOVE => {
                if !self.preview.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.preview.hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                        let _ = KillTimer(Some(self.hwnd), TIMER_PREVIEW_HIDE);
                    }
                    self.preview.tracking = true;
                }
                let hover = self.preview.cells.iter().position(|c| contains(c, x, y));
                let close = hover.is_some_and(|n| contains(&self.preview_close_rect(&self.preview.cells[n]), x, y));
                if hover != self.preview.hover || close != self.preview.hover_close {
                    self.preview.hover = hover;
                    self.preview.hover_close = close;
                    unsafe {
                        let _ = InvalidateRect(Some(self.preview.hwnd), None, false);
                    }
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.preview.tracking = false;
                self.preview.hover = None;
                self.preview.hover_close = false;
                unsafe {
                    let _ = InvalidateRect(Some(self.preview.hwnd), None, false);
                    SetTimer(Some(self.hwnd), TIMER_PREVIEW_HIDE, 300, None);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP | WM_MBUTTONUP => {
                let Some(n) = self.preview.cells.iter().position(|c| contains(c, x, y)) else { return Some(LRESULT(0)) };
                let win = self.preview.wins[n];
                let close = msg == WM_MBUTTONUP || contains(&self.preview_close_rect(&self.preview.cells[n]), x, y);
                if close {
                    apps::close(win);
                    self.schedule_refresh();
                } else {
                    self.hide_preview();
                    apps::activate(win);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}
