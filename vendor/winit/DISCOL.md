# winit 0.30.13, copia con dos cambios

Copia de crates.io activada con `[patch.crates-io]` en el `Cargo.toml` raíz,
solo con la plataforma Windows (sin ejemplos, pruebas ni historial).

1. En `src/platform_impl/windows/keyboard_layout.rs`, la tabla de
teclas de cada combinación de modificadores se ajusta a su tamaño
(`shrink_to_fit`). La original reserva 512 huecos por tabla, 320 KB por
distribución de teclado, desde la primera tecla y hasta cerrar la app.
2. En `src/platform_impl/windows/event_loop.rs`, `WM_DESTROY` suelta esas
tablas: en la bandeja no hay teclado que leer.

Al subir de versión: copiar el crate nuevo y repetir los cambios, o quitar esta
copia si winit ya lo hace.
