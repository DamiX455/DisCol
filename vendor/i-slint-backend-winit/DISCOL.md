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
- `live.rs` (nuevo): un fondo vivo detrás de toda la interfaz de una ventana.
  Con uno puesto (`set_backdrop`), la interfaz se pinta sobre transparente y
  por baldosas enteras de 64×16; cada banda pasa por `Backdrop::compose`
  antes de copiarse a la ventana. `step` pinta un paso del fondo: solo las
  baldosas que el propio fondo entrega, sin volver a pintar la interfaz.
  `render_offscreen` pinta lo mismo en memoria, para `crates/app/tests/live_backdrop.rs`.
- `Cargo.toml`: sin `svg` en `i-slint-core`. La app no tiene imágenes SVG y
  resvg ocupa más de 1 MB del ejecutable.

Necesita `vendor/i-slint-renderer-software`, que sabe pintar `Path` línea a
línea y soltar sus cachés.

Al subir de versión de Slint: copiar los tres crates nuevos, repetir estos
cambios y pasar `tools/guardian-memoria.ps1`.
