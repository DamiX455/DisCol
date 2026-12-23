# Atlas de Lily, versión 1

Cada archivo contiene imágenes completas e independientes de 256 × 384. El origen es la esquina superior izquierda. El alfa es recto. Para componer en una superficie premultiplicada, multiplicar RGB por alfa una vez. La parte inferior del lienzo actúa como borde de recorte para `asoma`.

Los enteros son sin signo, little-endian y sin relleno. Las posiciones y los índices empiezan en cero. No interpretar el archivo como una estructura nativa alineada.

## Cabecera de 16 bytes

| Byte | Tipo | Valor |
|---|---|---|
| 0 | 4 bytes | ASCII `LILY` |
| 4 | u16 | Versión 1 |
| 6 | u16 | Ancho 256 |
| 8 | u16 | Alto 384 |
| 10 | u16 | FPS 12 |
| 12 | u16 | N, número de clips |
| 14 | u16 | M, número de fotogramas lógicos |

## Directorio e índice

El directorio empieza en 16. Cada uno de los N registros ocupa 48 bytes.

| Byte relativo | Tipo | Campo |
|---|---|---|
| 0 | 40 bytes | Nombre ASCII completado con ceros |
| 40 | u32 | Primer índice global |
| 44 | u16 | Cantidad de fotogramas |
| 46 | u16 | Tiempos musicales del bucle, cero si no se sincroniza |

El índice empieza en `I = 16 + 48*N`. Cada una de sus M entradas contiene dos u32 consecutivos, desplazamiento absoluto en bytes y longitud en bytes. Desde `I + 8*M` hay contenedores RIFF WebP con VP8 con pérdida y ALPH. Se reutilizan los bloques idénticos. Los desplazamientos pueden repetirse o retroceder.

Para mostrar el fotograma local j, buscar el nombre recorriendo registros de 48 bytes y conservar solo su primer índice y cantidad. Comprobar `j < cantidad` y `primero + cantidad <= M`. Leer 8 bytes en `I + 8*(primero+j)`. Comprobar que el bloque está íntegro en la zona de datos antes de reservar memoria. Usar aritmética comprobada de 64 bits, rechazar dimensiones distintas incluso dentro del WebP y limitar el bloque a 128 KiB. Leer ese bloque y decodificar en un búfer reutilizable de 393 216 bytes RGBA. No se necesita el fotograma anterior. Al ocultar la ventana, suspender la animación.

## Reproducción

Los ocho trajes son `base`, `rock`, `lofi`, `electronica`, `clasica`, `navidad`, `halloween` y `verano`. Todos llevan pelo largo y las mismas claves.

| Claves | Fotogramas | Uso |
|---|---:|---|
| quieta, dormida | 36 | Bucle de 3 s |
| sentada | 24 | Bucle de 2 s |
| baila-suave, baila, baila-fuerte | 24 | Cuatro tiempos de seis fotogramas |
| se-pone-auriculares | 30 | Gesto de 2,5 s |
| canta, saluda-manana, saluda-tarde, saluda-noche, asoma, clic-giro | 24 | Gesto de 2 s |
| clic-risa, clic-sorpresa | 18 | Gesto de 1,5 s |
| mirada | 9 | Poses de izquierda a derecha, filas arriba, centro y abajo, desde la perspectiva del espectador |

Los gestos empiezan en la pose inicial de `quieta`. Al terminar, volver al índice 0 de `quieta`. La última clave de cierre de Blender se omite. Con movimiento reducido se puede mostrar `quieta` en 0. La mirada central es 4. Para sincronizar bailes usar `floor(6 * (tiempo_mod_4 + fase))`, con tiempo entero de 0 a 3 y fase en [0,1). A 120 BPM equivale a 12 fps.

Solo `base.lily` incluye seis juegos adicionales de las mismas claves con los prefijos `coleta/`, `trenzas/`, `gafas/`, `gorro/`, `auriculares/` y `lazo/`. Por ejemplo, `trenzas/baila`. Cada variante incluye el cuerpo entero y se elige individualmente. En `auriculares/se-pone-auriculares` ajusta los que ya lleva.
