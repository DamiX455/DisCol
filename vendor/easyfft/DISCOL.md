# easyfft mínimo

nnnoiseless (la supresión de ruido) solo transforma ventanas reales de 960
muestras, pero easyfft arrastra rustfft y realfft enteros, con un algoritmo
SSE/AVX por tamaño: cerca de 1 MB en el ejecutable. Este crate, escrito para
DisCol, ofrece la misma API que nnnoiseless usa con una sola FFT de radios 2,
3, 4 y 5. Se activa con `[patch.crates-io]` en el `Cargo.toml` raíz.

Pruebas: `cargo test --manifest-path vendor/easyfft/Cargo.toml` (contra la
DFT directa).
