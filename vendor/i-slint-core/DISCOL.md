# i-slint-core 1.19.1, copia con tres cambios

Copia de crates.io (sin `tests/` ni las imágenes de prueba), activada con
`[patch.crates-io]` en el `Cargo.toml` raíz. Licencias en `LICENSES/`.

1. En `textlayout/sharedparley/cache.rs`, la caché de textos ya
medidos (unos 4,7 KB por texto) guarda 256 en vez de 1024, y `trim` suelta los
que no se dibujan sin esperar a pasar de ese número. A diferencia de
`clear_all`, conserva las entradas vacías: si se quitan, un diseño que midió un
texto deja de enterarse de que ese texto cambió.
2. En `textlayout/sharedparley/shaping.rs`, `forget_shaping_tables` suelta las
tablas de las fuentes (unos 200 KB) mientras no hay ventana.
3. En `translations.rs`, las traducciones embebidas no eligen solas el idioma de
Windows al abrir la primera ventana: se empieza en español y lo decide
`crates/app/src/ui/idioma.rs`. Tampoco cambian el separador decimal: con la coma del
portugués, los dibujos (`Path`) hechos con números no se pintaban.

Al subir de versión de Slint: ver `vendor/i-slint-backend-winit/DISCOL.md`.
