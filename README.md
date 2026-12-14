# LucentLite

Dock flotante de vidrio que reemplaza la barra de tareas de Windows 11. Rust nativo, sin navegador ni WebView:
unos 11 MB de memoria privada y 0 % de CPU en reposo (medido: 0 ms de CPU en 30 s).

Inspirado en [Lucent](https://github.com/Ayoub-Yone/Lucent) (MIT): mismo diseño de cápsula, temas, tamaños y widgets,
y sus ideas para ocultar y restaurar la barra de Windows de forma segura.

## Qué tiene

- **Inicio y apps centrados** (como Windows 11; opción para ponerlos a la izquierda): las mismas apps ancladas y en
  el mismo orden que la barra de Windows, incluidas las de la Store (Terminal, WhatsApp…), más las abiertas, con
  indicador de la activa. Clic: abre, trae al frente, minimiza o rota entre ventanas. Clic medio: nueva ventana.
- **Vista previa de las ventanas** al pasar el mouse por una app abierta: miniaturas en vivo; clic para ir a la
  ventana, ✕ o clic medio para cerrarla.
- **Clic en un espacio libre del dock**: ninguna ventana queda activa, como en la barra de Windows.
- **Clic derecho como en Windows**:
  - En una app, su lista de saltos real: tareas (p. ej. *Nueva ventana de incógnito*), recientes o frecuentes,
    categorías propias (*Más visitado* de Brave, juegos de Steam…), abrir la app y cerrar sus ventanas.
  - En Inicio, el menú de Win+X.
  - En red, volumen o batería, y en el reloj, los accesos a su configuración.
  - En un espacio libre o en una tarjeta, el Administrador de tareas, la configuración de la barra de tareas,
    mostrar el escritorio, el menú de Win+X y el menú del dock (temas, widgets…).
- **Bandeja del sistema real**: los íconos originales de cada app, con su propio menú del clic derecho, su acción del
  clic izquierdo y doble clic, y su tooltip, igual que la bandeja de Windows. Los que Windows muestra junto al reloj
  (Configuración > Barra de tareas) van al lado del `^`; el resto, en el panel del `^`. Desde el menú del dock,
  *Íconos junto al reloj* elige cuáles mostrar.
- **Red, volumen y batería** con los íconos de Windows. Clic: ajustes rápidos. Rueda: volumen. Clic medio: silenciar.
- **Widgets**: música (con carátula y controles), uso de Claude (sesión y semanal), calendario (con enlace iCal),
  reloj, buscar, CPU, RAM, volumen e idioma del teclado.
- **Personalización** (clic derecho en un espacio libre del dock): 17 temas (incluido *Tono del sistema*, que sigue el modo claro u oscuro de Windows), vidrio *Cristal* (transparente, por
  defecto), *Desenfoque* o *Esmerilado* (si los efectos de transparencia de Windows están apagados, estos dos se
  ven como vidrio ahumado sin desenfoque, porque Windows no permite desenfocar), 4 tamaños, 8 colores de acento, imagen propia para el botón de Inicio, ancho completo
  o ajustado, tooltips y reloj de 24 h. Todo se guarda en `%APPDATA%\LucentLite\config.json`.
- **El tema también en Windows** (opción *Aplicar el tema también a Windows*, activada por defecto): modo claro u
  oscuro y color de acento; con los temas de color, Inicio y los menús de Windows toman ese color. Los colores
  originales se guardan en `%APPDATA%\LucentLite\windows_colors.json` y vuelven con *Tono del sistema* o al
  desactivar la opción.
- Las ventanas maximizadas llegan justo hasta el dock, sin franja de fondo entre ambos. El dock se esconde en juegos y videos a pantalla completa.

### Cómo recibe los íconos de la bandeja

Igual que RetroBar: el dock crea su propia ventana `Shell_TrayWnd`, que es donde las apps mandan sus íconos, y le
reenvía todo a Explorer. Así la barra de Windows sigue al día: al salir del dock (o si se cae), los íconos siguen ahí.
Las apps que no vuelven a registrar su ícono al arrancar el dock aparecen la próxima vez que lo actualizan.

## Cambios en 0.2.6

- Opción *Iniciar con Windows* en el menú del dock.

## Cambios en 0.2.5

- Tema nuevo *Rosa brillante*.
- Actualización automática: el dock revisa GitHub al arrancar y cada 6 horas, y usa la versión nueva desde el
  siguiente inicio. Se desactiva en el menú (*Actualizar automáticamente*).

Para publicar una versión: subí el número en `Cargo.toml`, compilá, copiá el .exe a `dist/`, escribí en
`dist/version.txt` la versión y el tamaño del .exe en bytes (p. ej. `0.2.5 790000`) y hacé push.

## Cambios en 0.2.4

- Tema nuevo *Rosa pastel*.
- El dock cambia de color al momento al elegir otro tema (el aviso a Windows ya no lo bloquea).

## Cambios en 0.2.3

- La vista previa muestra también el contenido de las ventanas minimizadas, no solo el ícono de la app.

## Cambios en 0.2.2

- El dock vuelve a reservar su espacio: las ventanas llegan hasta él, sin quedar por debajo.
- Vista previa de las ventanas al pasar el mouse por una app.
- Clic en un espacio libre: ninguna ventana queda activa.
- El tema se aplica también a Windows (modo, acento y color de Inicio).

## Cambios en 0.2.1

- El dock ya no reserva espacio: las ventanas ocupan toda la pantalla y él queda por encima.
- El clic derecho en un espacio libre o en una tarjeta incluye las opciones de la barra de Windows.

## Cambios en 0.2.0

- Tema nuevo *Tono del sistema*.
- *Desenfoque* y *Esmerilado* ya no muestran un rectángulo detrás del dock; usan las esquinas redondeadas de Windows 11.
- *Cristal* ya no se queda en negro al cambiar desde *Desenfoque* o *Esmerilado*.

## Atajos

| Atajo | Qué hace |
|---|---|
| `Ctrl+Alt+Shift+D` | Alterna entre el dock y la barra de Windows |
| `Ctrl+Alt+Shift+R` | Sale y devuelve la barra de Windows |

## Si algo sale mal

Si el proceso muere de golpe (p. ej. desde el Administrador de tareas), la barra de Windows queda oculta.
Para devolverla, ejecutá:

```powershell
D:\LucentLite\target\release\lucent-lite.exe --restore
```

Volver a abrir el dock también la repara.

## Instalar

Abrí `dist\instalar-lucentlite.exe`: descarga la última versión a `%LOCALAPPDATA%\Programs\LucentLite`, pregunta si
debe iniciar con Windows y la abre.

## Usarlo en otro ordenador (portable)

No necesita instalación: copiá `dist\lucent-lite.exe` (unos 680 KB) a cualquier carpeta y abrilo. La configuración se
crea sola en `%APPDATA%\LucentLite`. Para quitarlo: `Ctrl+Alt+Shift+R` (o *Salir y restaurar la barra*), borrá el
.exe y, si querés, esa carpeta de configuración. Antes de borrarlo, desactivá *Aplicar el tema también a Windows*
para recuperar tus colores.

### Que arranque al iniciar sesión

Clic derecho en un espacio libre del dock y marcá *Iniciar con Windows*. Se hace una vez por usuario; conviene
tener antes el .exe en una carpeta fija (p. ej. `%LOCALAPPDATA%\Programs\LucentLite`).

## Compilar

```powershell
cargo build --release
```

El ejecutable queda en `target\release\lucent-lite.exe`.
