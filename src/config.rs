//! Configuración del usuario en `%APPDATA%\LucentLite\config.json`. Se edita desde el menú del clic derecho
//! (o a mano: "Abrir archivo de configuración" y luego "Recargar").

use serde::{Deserialize, Serialize};

use crate::gfx::{rgba, Color};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: String,
    /// Para los temas de vidrio: "crystal" (transparente, sin desenfoque), "blur" (desenfoque nítido) o "frost"
    /// (esmerilado). Los tres los compone Windows: ninguno captura la pantalla.
    pub glass: String,
    pub size: String,
    /// Color de acento, `#RRGGBB`.
    pub accent: String,
    /// `true`: la cápsula ocupa todo el ancho. `false`: se ajusta al contenido y queda centrada.
    pub full_width: bool,
    /// `true`: Inicio y las apps van centrados (como Windows 11). `false`: a la izquierda.
    pub center_apps: bool,
    /// Widgets en orden: search, media, claude, calendar, cpu, ram, volume, language, tray, clock.
    pub widgets: Vec<String>,
    /// Imagen propia para el botón de Inicio (PNG, JPG, GIF, BMP). Vacío = las cuatro casillas.
    pub start_image: String,
    /// Enlace iCal (.ics) para el widget de calendario. Vacío = solo la fecha.
    pub calendar_ics: String,
    pub clock_24h: bool,
    /// Tooltip con el nombre de la app al pasar el mouse.
    pub tooltips: bool,
    /// Íconos de la bandeja (ruta del .exe en minúsculas) que el usuario quiere junto al reloj / detrás de ^,
    /// además de lo que diga Windows (Configuración > Barra de tareas).
    pub tray_show: Vec<String>,
    pub tray_hide: Vec<String>,
    /// `true`: el tema también se aplica a Windows (modo claro u oscuro, acento, color de Inicio).
    pub system_colors: bool,
    /// `true`: al pasar el mouse por una app abierta se ven sus ventanas en miniatura.
    pub previews: bool,
    /// `true`: se descargan las versiones nuevas de GitHub.
    pub auto_update: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            theme: "liquid-glass".into(),
            glass: "crystal".into(),
            size: "medium".into(),
            accent: "#0A84FF".into(),
            full_width: true,
            center_apps: true,
            widgets: ["media", "claude", "calendar", "tray", "system", "clock"].iter().map(|s| s.to_string()).collect(),
            start_image: String::new(),
            calendar_ics: String::new(),
            clock_24h: true,
            tooltips: true,
            tray_show: Vec::new(),
            tray_hide: Vec::new(),
            system_colors: true,
            previews: true,
            auto_update: true,
        }
    }
}

pub const ALL_WIDGETS: &[(&str, &str)] = &[
    ("search", "Buscar"),
    ("media", "Música"),
    ("claude", "Uso de Claude"),
    ("calendar", "Calendario"),
    ("cpu", "CPU"),
    ("ram", "Memoria RAM"),
    ("volume", "Volumen"),
    ("language", "Idioma del teclado"),
    ("tray", "Bandeja del sistema (^)"),
    ("system", "Red, volumen y batería"),
    ("clock", "Reloj"),
];

fn path() -> Option<std::path::PathBuf> {
    crate::taskbar::data_dir().map(|d| d.join("config.json"))
}

pub fn config_path_string() -> String {
    path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

impl Config {
    pub fn load() -> Config {
        let cfg = path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<Config>(&t).ok());
        match cfg {
            Some(c) => c,
            None => {
                let c = Config::default();
                c.save();
                c
            }
        }
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, text);
        }
    }

    pub fn has(&self, widget: &str) -> bool {
        self.widgets.iter().any(|w| w == widget)
    }

    /// Activa o desactiva un widget, manteniendo el orden de `ALL_WIDGETS`.
    pub fn toggle(&mut self, widget: &str) {
        if self.has(widget) {
            self.widgets.retain(|w| w != widget);
        } else {
            let mut list: Vec<String> = Vec::new();
            for (id, _) in ALL_WIDGETS {
                if *id == widget || self.has(id) {
                    list.push(id.to_string());
                }
            }
            self.widgets = list;
        }
    }

    pub fn accent_color(&self) -> Color {
        parse_hex(&self.accent).unwrap_or(rgba(0x0a84ff, 1.0))
    }
}

pub fn parse_hex(s: &str) -> Option<Color> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(|v| rgba(v, 1.0))
}

// ------------------------------------------------------------------------------------------------ temas

/// Cómo se ve el fondo detrás de la cápsula.
#[derive(Clone, Copy, PartialEq)]
pub enum Backdrop {
    /// Desenfoque nítido (vidrio claro).
    Blur,
    /// Acrílico de Windows (vidrio esmerilado).
    Acrylic,
    /// Sin efecto: color sólido o totalmente transparente.
    None,
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub backdrop: Backdrop,
    pub surface: Color,
    pub border: Color,
    pub card: Color,
    pub card_border: Color,
    pub card_hover: Color,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub track: Color,
    /// Brillo superior de la cápsula (borde especular).
    pub sheen: f32,
    pub light: bool,
    /// Color del menú/popup.
    pub menu: Color,
}

pub const THEMES: &[(&str, &str)] = &[
    ("system", "Tono del sistema"),
    ("liquid-glass", "Vidrio líquido"),
    ("matte-glass", "Vidrio mate"),
    ("white", "Blanco escarcha"),
    ("beige", "Beige"),
    ("obsidian", "Obsidiana"),
    ("cobalt", "Cobalto"),
    ("purple", "Púrpura"),
    ("teal", "Verde azulado"),
    ("frost", "Frost"),
    ("rose", "Rosa"),
    ("pastel-pink", "Rosa pastel"),
    ("bright-pink", "Rosa brillante"),
    ("orange", "Naranja"),
    ("cerulean", "Cerúleo"),
    ("black", "Negro OLED"),
    ("transparent", "Transparente"),
];

pub const GLASS: &[(&str, &str)] = &[
    ("crystal", "Cristal (transparente)"),
    ("blur", "Desenfoque"),
    ("frost", "Esmerilado"),
];

/// Tema con el modo de vidrio elegido aplicado (solo afecta a los temas de vidrio).
pub fn theme_for(cfg: &Config) -> Theme {
    if cfg.theme == "system" {
        return system_theme(crate::sys::system_light());
    }
    let mut t = theme(&cfg.theme);
    if matches!(cfg.theme.as_str(), "liquid-glass" | "matte-glass") {
        match cfg.glass.as_str() {
            "crystal" => {
                t.backdrop = Backdrop::None;
                t.surface = Color { a: t.surface.a * 0.45, ..t.surface };
            }
            "frost" => t.backdrop = Backdrop::Acrylic,
            _ => t.backdrop = Backdrop::Blur,
        }
    }
    t
}

pub const ACCENTS: &[(&str, &str)] = &[
    ("#0A84FF", "Azul"),
    ("#5E5CE6", "Índigo"),
    ("#BF5AF2", "Púrpura"),
    ("#FF375F", "Rosa"),
    ("#FF453A", "Rojo"),
    ("#FF9F0A", "Naranja"),
    ("#30D158", "Verde"),
    ("#64D2FF", "Celeste"),
];

fn mix(a: u32, b: u32, t: f32) -> Color {
    let ca = rgba(a, 1.0);
    let cb = rgba(b, 1.0);
    Color { r: ca.r + (cb.r - ca.r) * t, g: ca.g + (cb.g - ca.g) * t, b: ca.b + (cb.b - ca.b) * t, a: 1.0 }
}

/// Barra mate del color de un ícono de la app (como `matte()` en Lucent).
fn matte(tile: u32, light: bool) -> Theme {
    let (ink, toward) = if light { (0x111113, 0x000000) } else { (0xf5f5f7, 0xffffff) };
    Theme {
        backdrop: Backdrop::None,
        surface: rgba(tile, 1.0),
        border: rgba(0, 0.0),
        card: mix(tile, toward, if light { 0.05 } else { 0.08 }),
        card_border: rgba(0, 0.0),
        card_hover: mix(tile, toward, if light { 0.09 } else { 0.14 }),
        text: rgba(ink, 1.0),
        muted: rgba(ink, 0.72),
        faint: rgba(ink, 0.42),
        track: if light { rgba(0, 0.09) } else { rgba(0xffffff, 0.12) },
        sheen: 0.0,
        light,
        menu: rgba(tile, 1.0),
    }
}

/// Fondo opaco que sigue el modo claro u oscuro de Windows, con los contornos de las tarjetas.
fn system_theme(light: bool) -> Theme {
    let mut t = matte(if light { 0xf3f3f3 } else { 0x050506 }, light);
    let line = if light { rgba(0, 0.12) } else { rgba(0xffffff, 0.14) };
    t.border = line;
    t.card_border = line;
    t
}

pub fn theme(id: &str) -> Theme {
    match id {
        "matte-glass" => Theme {
            backdrop: Backdrop::Acrylic,
            surface: rgba(0x0e0f14, 0.42),
            border: rgba(0xffffff, 0.14),
            card: rgba(0xffffff, 0.06),
            card_border: rgba(0xffffff, 0.09),
            card_hover: rgba(0xffffff, 0.12),
            text: rgba(0xf2f2f5, 1.0),
            muted: rgba(0xe8e8f0, 0.66),
            faint: rgba(0xe8e8f0, 0.38),
            track: rgba(0xffffff, 0.13),
            sheen: 0.12,
            light: false,
            menu: rgba(0x1a1b20, 0.92),
        },
        "white" => Theme {
            backdrop: Backdrop::Blur,
            surface: rgba(0xf9f9f7, 0.92),
            border: rgba(0x000000, 0.07),
            card: rgba(0xeeeeeb, 0.9),
            card_border: rgba(0, 0.0),
            card_hover: rgba(0xe5e5e2, 0.95),
            text: rgba(0x111113, 1.0),
            muted: rgba(0x3c3c43, 0.7),
            faint: rgba(0x3c3c43, 0.4),
            track: rgba(0x000000, 0.08),
            sheen: 0.85,
            light: true,
            menu: rgba(0xfafaf8, 0.97),
        },
        "beige" => Theme {
            backdrop: Backdrop::None,
            surface: rgba(0xf0ebe4, 1.0),
            border: rgba(0x3c2814, 0.09),
            card: rgba(0xdcd5cc, 1.0),
            card_border: rgba(0, 0.0),
            card_hover: rgba(0xd3cbc1, 1.0),
            text: rgba(0x1d1813, 1.0),
            muted: rgba(0x463728, 0.72),
            faint: rgba(0x463728, 0.42),
            track: rgba(0x3c2814, 0.09),
            sheen: 0.8,
            light: true,
            menu: rgba(0xf0ebe4, 1.0),
        },
        "obsidian" => matte(0x141414, false),
        "cobalt" => matte(0x233c96, false),
        "purple" => matte(0x451b71, false),
        "teal" => matte(0x2c6d6c, false),
        "frost" => matte(0xe6e6e6, true),
        "rose" => matte(0xd35077, true),
        // Texto ciruela casi negro sobre rosa claro: contraste alto también en los textos secundarios.
        "pastel-pink" => Theme {
            text: rgba(0x2b0f1a, 1.0),
            muted: rgba(0x2b0f1a, 0.84),
            faint: rgba(0x2b0f1a, 0.66),
            ..matte(0xf8d3df, true)
        },
        // El "Rosa brillante" de Windows. Las tarjetas se oscurecen (no se aclaran) para que el blanco se lea.
        "bright-pink" => Theme {
            card: mix(0xea005e, 0x000000, 0.12),
            card_hover: mix(0xea005e, 0x000000, 0.22),
            text: rgba(0xffffff, 1.0),
            muted: rgba(0xffffff, 0.96),
            faint: rgba(0xffffff, 0.85),
            ..matte(0xea005e, false)
        },
        "orange" => matte(0xe46731, true),
        "cerulean" => matte(0x137fa8, false),
        "black" => Theme {
            backdrop: Backdrop::None,
            surface: rgba(0x000000, 1.0),
            border: rgba(0, 0.0),
            card: rgba(0x000000, 1.0),
            card_border: rgba(0, 0.0),
            card_hover: rgba(0xffffff, 0.12),
            text: rgba(0xf4f4f5, 1.0),
            muted: rgba(0xe4e4e7, 0.6),
            faint: rgba(0xe4e4e7, 0.32),
            track: rgba(0xffffff, 0.12),
            sheen: 0.0,
            light: false,
            menu: rgba(0x000000, 1.0),
        },
        "transparent" => Theme {
            backdrop: Backdrop::None,
            surface: rgba(0, 0.0),
            border: rgba(0xffffff, 0.18),
            card: rgba(0, 0.0),
            card_border: rgba(0xffffff, 0.18),
            card_hover: rgba(0xffffff, 0.1),
            text: rgba(0xffffff, 1.0),
            muted: rgba(0xffffff, 0.82),
            faint: rgba(0xffffff, 0.55),
            track: rgba(0xffffff, 0.28),
            sheen: 0.0,
            light: false,
            menu: rgba(0x181a20, 0.92),
        },
        // Vidrio líquido (por defecto).
        _ => Theme {
            backdrop: Backdrop::Blur,
            surface: rgba(0x101218, 0.22),
            border: rgba(0xffffff, 0.20),
            card: rgba(0xffffff, 0.045),
            card_border: rgba(0xffffff, 0.14),
            card_hover: rgba(0xffffff, 0.09),
            text: rgba(0xf5f5f7, 1.0),
            muted: rgba(0xebebf5, 0.7),
            faint: rgba(0xebebf5, 0.4),
            track: rgba(0xffffff, 0.16),
            sheen: 0.2,
            light: false,
            menu: rgba(0x1c1e24, 0.86),
        },
    }
}

// ------------------------------------------------------------------------------------------------ tamaños

/// Medidas en píxeles lógicos (las de Lucent).
#[derive(Clone, Copy)]
pub struct Size {
    pub height: f32,
    pub padding: f32,
    pub gap: f32,
    pub unit: f32,
    pub radius: f32,
    pub card_radius: f32,
    pub icon: f32,
    pub font: f32,
    pub small: f32,
    pub large: f32,
}

pub const SIZES: &[(&str, &str)] = &[("xs", "Mini"), ("compact", "Compacto"), ("medium", "Mediano"), ("large", "Grande")];

pub fn size(id: &str) -> Size {
    let s = |height, padding, gap, unit, radius: f32, icon, font, small, large| Size {
        height,
        padding,
        gap,
        unit,
        radius,
        card_radius: (radius - padding - 1.0).max(8.0),
        icon,
        font,
        small,
        large,
    };
    match id {
        "xs" => s(34.0, 3.0, 4.0, 76.0, 17.0, 20.0, 11.0, 9.0, 14.0),
        "compact" => s(40.0, 4.0, 5.0, 86.0, 20.0, 24.0, 12.0, 10.0, 15.0),
        "large" => s(58.0, 6.0, 7.0, 116.0, 22.0, 36.0, 14.0, 12.0, 19.0),
        _ => s(48.0, 5.0, 6.0, 100.0, 22.0, 30.0, 13.0, 11.0, 17.0),
    }
}
