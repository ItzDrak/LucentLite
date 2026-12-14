//! "Iniciar con Windows": un valor en la clave Run del usuario (no hace falta ser administrador).

use std::path::{Path, PathBuf};

use windows::Win32::System::Registry::REG_SZ;

use crate::syscolor::{delete, read, write};

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const NAME: &str = "LucentLite";

/// Accesos directos al dock creados a mano en la carpeta Inicio (`shell:startup`).
fn shortcuts() -> Vec<PathBuf> {
    let Some(appdata) = std::env::var_os("APPDATA") else { return Vec::new() };
    let dir = PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup");
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            name.contains("lucent") && name.ends_with(".lnk")
        })
        .collect()
}

pub fn enabled() -> bool {
    read(RUN, NAME).is_some() || !shortcuts().is_empty()
}

pub fn set(on: bool) {
    if let Ok(exe) = std::env::current_exe() {
        set_for(&exe, on);
    }
}

pub fn set_for(exe: &Path, on: bool) {
    // Al activar o desactivar se quitan los accesos directos, para que quede una sola forma de arranque.
    for p in shortcuts() {
        let _ = std::fs::remove_file(p);
    }
    if !on {
        delete(RUN, NAME);
        return;
    }
    let data: Vec<u8> = crate::apps::wide(&format!("\"{}\"", exe.display())).iter().flat_map(|c| c.to_le_bytes()).collect();
    write(RUN, NAME, REG_SZ.0, &data);
}
