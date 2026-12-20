# i-slint-renderer-software 1.19.1, copia con tres cambios

Copia de crates.io activada con `[patch.crates-io]` en el `Cargo.toml` raíz.
Licencias en `LICENSES/`.

Primer cambio: `render_by_line` dibuja los elementos `Path` (los iconos). El
original los omite y solo los pinta sobre un búfer del tamaño de la ventana.
Aquí su máscara se rasteriza igual y pasa a la escena como la de una letra
(`PrepareScene::push_path_mask` en `lib.rs`, `clipped_mask` en `path.rs`). Un
`Path` relleno con un degradado sigue sin verse: la app no tiene ninguno.

Segundo cambio: `trim_caches` y `window_gone` (`lib.rs`) sueltan textos medidos,
letras dibujadas y geometría. La caché de letras (`fonts/vectorfont.rs`) cuenta
también lo que ocupa cada entrada, no solo sus píxeles, y baja de 1 MB a 512 KB.

Tercer cambio: `set_transparent_background` (`api.rs`) no pinta el color de
fondo de la ventana en `render_by_line`, para poner debajo un fondo vivo. La
alineación de la zona a repintar ya no exige que la ventana mida un múltiplo.

Al subir de versión de Slint: ver `vendor/i-slint-backend-winit/DISCOL.md`.
