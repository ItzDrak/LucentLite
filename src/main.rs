#![windows_subsystem = "windows"]
//! LucentLite: dock flotante con vidrio que reemplaza la barra de tareas de Windows 11, en Rust nativo.
//!
//! Atajos: Ctrl+Alt+Shift+R sale y devuelve la barra de Windows; Ctrl+Alt+Shift+D alterna dock / barra de Windows.
//! Si algo sale mal: `lucent-lite.exe --restore` repara la barra de Windows.

mod apps;
mod autostart;
mod config;
mod dock;
mod gfx;
mod installer;
mod jumplist;
mod net;
mod notify;
mod popup;
mod sys;
mod syscolor;
mod taskbar;
mod tray;
mod update;
mod widgets;

use std::io::Write;

use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::BufferedPaintInit;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

fn log(text: &str) {
    let Some(dir) = taskbar::data_dir() else { return };
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("log.txt")) {
        let _ = writeln!(f, "{text}");
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if std::env::args().any(|a| a == "--restore") {
        taskbar::init();
        taskbar::show_native();
        return;
    }

    let name = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    if name.is_some_and(|n| n.starts_with("instalar")) {
        installer::run();
        return;
    }

    // Una sola instancia.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\LucentLite.SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    // Pase lo que pase, la barra de Windows vuelve.
    std::panic::set_hook(Box::new(|info| {
        taskbar::show_native();
        log(&format!("panic: {info}"));
    }));

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = BufferedPaintInit();
    }
    taskbar::init();
    if config::Config::load().auto_update {
        update::start();
    }
    if let Err(e) = dock::run() {
        log(&format!("error: {e}"));
    }
    taskbar::show_native();
}
