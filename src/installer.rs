//! Instalador: el mismo programa, si el .exe se llama `instalar…`. Descarga la última versión publicada a
//! `%LOCALAPPDATA%\Programs\LucentLite`, pregunta por el inicio con Windows y abre el dock.

use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_OKCANCEL, MB_YESNO, IDOK,
    MESSAGEBOX_RESULT, MESSAGEBOX_STYLE,
};

use crate::apps::wide;

fn ask(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text = wide(text);
    unsafe { MessageBoxW(None, PCWSTR(text.as_ptr()), w!("Instalar LucentLite"), style) }
}

/// Deja el .exe en `dir` y devuelve su ruta. Si ya había uno (incluso abierto), lo reemplaza.
fn place(dir: &Path, data: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let exe = dir.join("lucent-lite.exe");
    if exe.exists() {
        crate::update::install(&exe, data)?;
    } else {
        std::fs::write(&exe, data)?;
    }
    Ok(exe)
}

pub fn run() {
    let intro = "Se descargará e instalará LucentLite, un dock que reemplaza la barra de tareas de Windows.\n\n\
                 También cambia los colores de Windows para que combinen con su tema (se puede desactivar en su menú).";
    if ask(intro, MB_OKCANCEL | MB_ICONINFORMATION) != IDOK {
        return;
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA") else { return };
    let Some(Some(data)) = crate::update::fetch("0.0.0") else {
        ask("No se pudo descargar. Revisa la conexión a internet y prueba en unos minutos.", MB_OK | MB_ICONERROR);
        return;
    };
    let exe = match place(&PathBuf::from(local).join("Programs\\LucentLite"), &data) {
        Ok(exe) => exe,
        Err(e) => {
            ask(&format!("No se pudo instalar: {e}"), MB_OK | MB_ICONERROR);
            return;
        }
    };
    if ask("¿Abrir LucentLite automáticamente al iniciar sesión?", MB_YESNO | MB_ICONQUESTION) == IDYES {
        crate::autostart::set_for(&exe, true);
    }
    match std::process::Command::new(&exe).spawn() {
        Ok(_) => ask(
            "Listo. Las opciones están en el clic derecho sobre un espacio libre del dock.\n\n\
             Si ya lo tenías abierto, la versión nueva se usará al reiniciarlo.",
            MB_OK | MB_ICONINFORMATION,
        ),
        Err(e) => ask(&format!("Instalado, pero no se pudo abrir: {e}"), MB_OK | MB_ICONERROR),
    };
}
