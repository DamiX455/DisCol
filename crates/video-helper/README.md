# dl-video-helper

El proceso que crea el pipe debe pasar su PID con `--parent-pid`, el nombre local con `--pipe` y un origen con `--source screen`, `--source window`, `--source camera` o `--source decode`. El auxiliar comprueba el PID del servidor antes de abrir la fuente y vigila el proceso incluso si otro hijo hereda el pipe. Los límites son 120 fps, 20 000 kbit/s y `--max-size` hasta 3840x2160 (por defecto 1280x720). `--source screen` exige `--monitor-at X:Y`, un punto de la pantalla elegida en el diálogo de DisCol (coordenadas virtuales, pueden ser negativas); si ya no está conectada, sale con el código 5. `--source window` exige `--window-id HWND:PID`; si esa ventana ya no existe o su HWND pertenece a otro proceso, sale con el código 6, y si Windows no deja capturarla, con el 4. `--audio on` empieza también con el sonido de la fuente. Cada 5 s escribe en stderr los fps reales enviados. La cámara solo admite 1280x720 a 30 fps.

## Captura sin borde y cambios en marcha

`src/wgc.rs` usa Windows Graphics Capture sin crates intermedios: pide `GraphicsCaptureAccessKind::Borderless` y apaga `IsBorderRequired`, así que Windows 11 no pinta el marco amarillo ni en ventanas ni en pantallas (comprobado con fotos de pantalla en la compilación 26200). Si Windows lo negara, la app recibe el aviso 6 y la captura sigue con borde. Hay un solo dispositivo D3D11 para todo el proceso, y sobrevive al cambiar de fuente.

Por el pipe, la app puede mandar durante la emisión (`src/ipc.rs`): 1 IDR, 2 parar, 3 pausa, 4 otra fuente o calidad (33 bytes detrás), 5 audio encendido y 6 apagado. La orden 4 no corta el vídeo: las marcas de tiempo siguen creciendo, el primer fotograma nuevo es un IDR y el auxiliar responde con un aviso, 1 (cambiado) o 2 (no se pudo: sigue lo de antes).

Los avisos son tramas con la marca 8 y un byte: 3 (el audio falló, el vídeo sigue), 4 (la imagen lleva cuatro segundos casi toda en negro, como llega el vídeo con DRM), 5 (la ventana pide a Windows que no se la capture) y 6 (borde). El auxiliar solo lo cuenta: no hay ninguna vía para capturar contenido protegido.

## Audio de la fuente

`src/audio.rs` usa el loopback por proceso de WASAPI (`VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK`). Con una ventana se oye solo su proceso y sus hijos (un navegador reproduce desde un proceso hijo, el mismo para todas las pestañas); con una pantalla, todo menos el árbol de DisCol, para que la llamada no haga eco. Sale como tramas con la marca 4: 20 ms de PCM de 16 bits estéreo a 48 kHz, con el contador de muestras como marca. En silencio no se envía nada y apagado no se abre nada. La app lo codifica en Opus y lo cifra igual que el vídeo.

## Decodificación (`--source decode`)

La app manda cada unidad de acceso H.264 ya descifrada con el tamaño del panel y recibe imágenes RGB24 de ese tamaño como mucho (protocolo en `src/dipc.rs`). El MFT H.264 de Microsoft decodifica por DXVA con un dispositivo D3D11 propio y el procesador de vídeo de la GPU escala y convierte a BGRA; solo vuelve a la CPU la imagen del panel. Sin DXVA, decodifica por software y escala en la CPU. Tras tres errores seguidos se abre otro decodificador (y, si el de hardware sigue fallando, uno por software).

No se usa el selector de Windows. En algunos equipos el paquete `Microsoft.Windows.CapturePicker` no está registrado para el usuario: el selector no llega a abrirse y devuelve «cancelado» al momento (medido el 18 de diciembre de 2026: 1,3 s, sin que arranque `CapturePicker.exe`). La lista de pantallas y ventanas es de la app. Al cerrarse la ventana capturada, el auxiliar termina el vídeo y sale con 0. Minimizada, WGC deja de entregar imágenes y se repite la última; la app lo avisa. Los fallos al abrir el origen salen sin enviar vídeo. El código 2 indica una orden desconocida. Stop, EOF y el fin del padre terminan el auxiliar con 0. La longitud del cuerpo de la trama IPC incluye cinco bytes de cabecera y admite hasta 1 MiB.

## Codificación y distribución

WGC presta la textura BGRA al procesador de vídeo D3D11. El procesador escala al tamaño de `--max-size` y escribe NV12 en superficies reutilizables del mismo dispositivo. Una muestra rastreada de Media Foundation mantiene cada superficie ocupada hasta que el MFT la libera.

Mientras cambia el tamaño de la ventana, cada captura se escala al tamaño de salida vigente. La primera captura que confirma 300 ms sin cambios renueva el procesador y sus superficies. El codificador solo se reconfigura si cambian las dimensiones de salida.

Si falla la conversión D3D11, la CPU convierte BGRA a NV12. El MFT de hardware puede recibir el resultado en memoria o, si ya se negoció DXGI, en superficies reutilizables del mismo dispositivo. Si falla la subida, se intenta de nuevo el MFT de hardware con entrada en memoria antes de recurrir al software. La cámara puede entregar directamente el búfer NV12 compacto de su lector. Si sus filas requieren compactación, se usa la reserva por software.

La feature `openh264` está activa por defecto y compila OpenH264 desde sus fuentes como última opción tras los MFT de hardware y de Microsoft. Para distribuir una compilación que use solo los MFT de Windows, se puede excluir la dependencia desde la raíz del repositorio.

```powershell
cargo build --offline --release --manifest-path crates/video-helper/Cargo.toml --no-default-features
```

Sin esa feature, el auxiliar devuelve un error si los dos MFT fallan. El análisis de NAL Annex B y la comprobación de slices B funcionan en ambas compilaciones.

## Fps reales por calidad (18 de diciembre de 2026)

Auxiliar release con `--monitor-at` sobre una pantalla de 2560×1440, MFT de hardware, 6 s desde el primer fotograma, escritorio casi estático (de ahí los bitrates bajos):

| Calidad | Pedido | Fps reales | IDR | Working set máx. del auxiliar |
| --- | --- | ---: | ---: | ---: |
| 720p | 60 fps · 4 Mbit/s | 60,3 | 4 | 68,4 MiB |
| 1080p | 60 fps · 8 Mbit/s | 60,2 | 4 | 69,5 MiB |
| 1080p | 90 fps · 10 Mbit/s | 90,3 | 4 | 68,8 MiB |
| 1080p | 120 fps · 12 Mbit/s | 120,4 | 4 | 68,8 MiB |
| 2K | 60 fps · 12 Mbit/s | 60,3 | 4 | 71,1 MiB |
| 2K | 90 fps · 16 Mbit/s | 90,4 | 4 | 71,2 MiB |
| 2K | 120 fps · 20 Mbit/s | 120,4 | 4 | 71,2 MiB |

### RAM mientras se comparte

`app_mock` con el auxiliar real (`DL_MOCK_AUXILIAR_REAL=1`, `DL_MOCK_VIDEO=1440x120`), emitiendo con DAVE al servidor de voz falso de 127.0.0.1: la app pasa de unos 13 a 16 MB privados, y el auxiliar ocupa 92–107 MB privados (68–71 MB de working set) y solo vive mientras se comparte. Crear un dispositivo D3D11 vacío con el controlador NVIDIA de este equipo ya cuesta 49,6 MB privados, así que el auxiliar no puede bajar de 25 MB con codificación por GPU. Ya usa un solo dispositivo, texturas al tamaño de salida, superficies NV12 bajo demanda y un búfer WGC. El Segment Heap se probó y se descartó: subía la memoria privada de 91,6–93,1 a 94,6 MiB (1080p60) y de 103 a 105 MiB (2K120).

Por etapas, a 1080p60 sobre una pantalla de 2560×1440 (19 de diciembre de 2026, MiB privados): proceso con COM y Media Foundation 2,6; tras crear el dispositivo D3D11 49,9; con WGC y el procesador de vídeo 58,8; con el MFT de NVIDIA 93,4; en régimen 91. Unos 82 son del controlador de NVIDIA (dispositivo y codificador). `IDXGIDevice3::Trim` quita 0,3 MiB y `HeapOptimizeResources` 1,4 MiB, así que no se usan.

## Medición local

```powershell
cargo run --offline --release --manifest-path crates/video-helper/Cargo.toml --example capture_smoke
```

El ejemplo captura la pantalla principal (`--monitor-at 0:0`) y mide tres segundos sin guardar el vídeo. Las mediciones históricas de 1080p se hicieron recortando la superficie WGC, una opción que ya no existe.

Mediciones del 17 de diciembre de 2026 con el MFT de hardware, salida de 1280×720 a 30 fps y 2500 kbit/s. Cada ejecución entregó 91 fotogramas y 2 IDR. En las tres de 1080p, al cabo de 2,5 s se observaban dos texturas NV12 para 8 o 9 actualizaciones de WGC. El codificador repite la última imagen si la pantalla permanece estática.

| Entrada | Working set del auxiliar | Privada del auxiliar | Working set combinado | Privada combinada | Salida tras EOF |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1080p · 1 | 66,34 MiB | 90,63 MiB | 76,00 MiB | 92,97 MiB | 26,9 ms |
| 1080p · 2 | 66,25 MiB | 89,02 MiB | 75,89 MiB | 91,36 MiB | 37,9 ms |
| 1080p · 3 | 65,98 MiB | 88,38 MiB | 75,61 MiB | 90,72 MiB | 36,0 ms |
| 1440p | 66,86 MiB | 90,38 MiB | 76,51 MiB | 92,68 MiB | 27,1 ms |

El ejemplo consulta `GetProcessMemoryInfo` cada 10 ms. El working set del auxiliar es el máximo de Windows (`PeakWorkingSetSize`). La memoria privada es el máximo observado de `PrivateUsage`. Las columnas combinadas son los picos muestreados de la suma del auxiliar y el servidor del ejemplo. Todas las cifras usan 1 MiB = 1 048 576 bytes. Los valores dependen del controlador y de la actividad de la pantalla.

### Repetición a 1080p tras los ajustes de la tarea 31c

El 17 de diciembre de 2026 se repitió el ejemplo con el mismo recorte y el MFT de hardware. Las tres ejecuciones entregaron dos IDR cada una. Las actualizaciones de WGC y las superficies NV12 se contaron a los 2,5 segundos.

| Ejecución | Actualizaciones WGC | Superficies NV12 | Fotogramas en 3 s | Pico de working set del auxiliar | Pico de privada del auxiliar |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 26 | 3 | 92 | 69,83 MiB | 91,42 MiB |
| 2 | 12 | 2 | 91 | 66,99 MiB | 90,97 MiB |
| 3 | 8 | 2 | 91 | 66,37 MiB | 89,38 MiB |

El máximo de 69,83 MiB queda por debajo de los 70 MiB que usa el proyecto para el working set (`1MB` en PowerShell). En unidades decimales equivale a 73,22 MB.
