//! Actualización automática desde el repositorio de GitHub. `dist/version.txt` dice "versión tamaño"; si la versión
//! es más nueva, se descarga `dist/lucent-lite.exe` y reemplaza al actual. Se usa desde el siguiente arranque.

use std::path::Path;

const BASE: &str = "https://raw.githubusercontent.com/ItzDrak/LucentLite/main/dist/";

fn version(v: &str) -> Option<(u32, u32, u32)> {
    let mut p = v.split('.').map(|n| n.parse().ok());
    Some((p.next()??, p.next()??, p.next()??))
}

/// Tamaño del .exe publicado, si es de una versión más nueva que `current`.
fn newer(manifest: &str, current: &str) -> Option<usize> {
    let (v, size) = manifest.trim().split_once(' ')?;
    (version(v)? > version(current)?).then(|| size.parse().ok())?
}

/// Windows no deja sobrescribir un .exe en uso, pero sí renombrarlo.
pub(crate) fn install(exe: &Path, data: &[u8]) -> std::io::Result<()> {
    let (new, old) = (exe.with_extension("exe.new"), exe.with_extension("exe.old"));
    std::fs::write(&new, data)?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old)?;
    std::fs::rename(&new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe);
    })
}

fn get(name: &str) -> Option<Vec<u8>> {
    crate::net::get(&format!("{BASE}{name}"), "").filter(|(code, _)| *code == 200).map(|(_, body)| body)
}

/// El .exe publicado si es más nuevo que `current`. `None`: no hubo conexión.
pub(crate) fn fetch(current: &str) -> Option<Option<Vec<u8>>> {
    let manifest = String::from_utf8(get("version.txt")?).ok()?;
    let Some(size) = newer(&manifest, current) else { return Some(None) };
    let data = get("lucent-lite.exe")?;
    // Una descarga cortada o que todavía no coincide con version.txt no se instala.
    Some((data.len() == size && data.starts_with(b"MZ")).then_some(data))
}

/// `true` si quedó instalada una versión nueva.
fn check(exe: &Path) -> Option<bool> {
    let Some(data) = fetch(env!("CARGO_PKG_VERSION"))? else { return Some(false) };
    Some(install(exe, &data).is_ok())
}

/// Revisa al arrancar y cada 6 horas, en segundo plano.
pub fn start() {
    // La ruta se toma antes de renombrar nada.
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = std::fs::remove_file(exe.with_extension("exe.old"));
    std::thread::spawn(move || {
        // Instalada la nueva, no hay más que hacer hasta reiniciar.
        while check(&exe) != Some(true) {
            std::thread::sleep(std::time::Duration::from_secs(6 * 60 * 60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solo_versiones_mas_nuevas() {
        assert_eq!(newer("0.2.10 500\n", "0.2.9"), Some(500));
        assert_eq!(newer("0.2.5 500", "0.2.5"), None);
        assert_eq!(newer("0.2.4 500", "0.2.5"), None);
        assert_eq!(newer("404: Not Found", "0.2.5"), None);
    }

    #[test]
    fn reemplaza_el_exe() {
        let dir = std::env::temp_dir().join("lucentlite-update-test");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("lucent-lite.exe");
        std::fs::write(&exe, b"viejo").unwrap();
        install(&exe, b"nuevo").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"nuevo");
        assert_eq!(std::fs::read(exe.with_extension("exe.old")).unwrap(), b"viejo");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
