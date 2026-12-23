# i-slint-backend-winit 1.19.1, copia con cuatro cambios

Copia de crates.io (sin `tests/` ni `ios/`, que aquí no se usan), activada con
`[patch.crates-io]` en el `Cargo.toml` raíz. Licencias en `LICENSES/`.

Cambios frente al original:

- `renderer/sw_windows.rs` (nuevo) sustituye en Windows a `renderer/sw.rs`.
  softbuffer guarda siempre un búfer de ancho × alto × 4 bytes: 3 MB a
  1100×700 y 14 MB a 2560×1440. Aquí se pinta línea a línea en una banda de
  256 KB que se copia a la ventana cada vez que se llena, y que devuelve su
  memoria al descansar. La ventana conserva lo ya pintado (lo guarda DWM), así
  que los píxeles son los mismos. Un repintado de más de una banda espera a
  que DWM componga el fotograma anterior, para que no se vea a medias.
  Cada 15 s mientras pinta suelta los textos ya medidos que no dibuja, y tras
  15 s sin pintar, o al ocultarse la ventana, todos, más las letras dibujadas
  (`SoftwareRenderer::trim_caches`). Se rehacen al volver a dibujarse.
- `lib.rs`: elige ese archivo en Windows.
- `live.rs` y `renderer/strips.rs` (nuevos): un fondo vivo detrás de toda la
  interfaz de una ventana. Con uno puesto (`set_backdrop`), la interfaz se
  pinta sobre transparente y va a una pila de ventanas hijas por capas de 48
  líneas, que comparten un único mapa de bits de esa altura (la banda). Windows
  las compone sobre lo que el fondo ponga detrás (en DisCol, un vídeo,
  `crates/app/src/animated_bg/stage.rs`), así que un fotograma nuevo no vuelve
  a pintar la interfaz. Las ventanas hijas por capas piden declarar Windows 10
  en el manifiesto (`crates/app/res/discol.manifest`); ratón y teclado las
  atraviesan. `Backdrop::resize` avisa del tamaño tras cada pintado y `base` es
  el color de la propia ventana. Si Windows no deja crear las tiras, `refused`
  avisa y la ventana sigue sin fondo, opaca.
- `Cargo.toml`: sin `svg` en `i-slint-core`. La app no tiene imágenes SVG y
  resvg ocupa más de 1 MB del ejecutable.

Necesita `vendor/i-slint-renderer-software`, que sabe pintar `Path` línea a
línea y soltar sus cachés.

Al subir de versión de Slint: copiar los tres crates nuevos, repetir estos
cambios y pasar `tools/guardian-memoria.ps1`.
