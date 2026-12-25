# DisCol

Cliente de Discord para Windows escrito en Rust, hecho para gastar muy poca RAM: unos 9 MB recién abierto y sin navegador dentro. La interfaz usa Slint y se dibuja sin GPU. Está en español, inglés y portugués.

*Lightweight, unofficial Discord client for Windows, written in Rust. Around 9 MB of RAM when idle. Interface in Spanish, English and Portuguese.*

> **Aviso:** es un cliente no oficial. Discord prohíbe estos clientes en sus condiciones y puede bloquear la cuenta que los use. Úsalo bajo tu responsabilidad. DisCol no está afiliado a Discord Inc.

## Instalar

Descarga `DisCol-Instalador.exe` de la sección *Releases* y ábrelo. Necesita Windows 10 (2004) o posterior de 64 bits. El instalador no está firmado, así que Windows avisará de «editor desconocido».

Puedes entrar con correo y contraseña (en la página oficial de Discord, que se abre en una ventana aparte), con el código QR del móvil o con un token.

## LilyMusic

LilyMusic es el reproductor propio de DisCol: sin anuncios, sin cuentas y sin navegador. Suena desde fuentes libres (Audius, Internet Archive, Wikimedia Commons, Funkwhale, miles de emisoras de radio y, con una clave gratuita tuya, Jamendo) y desde tus propios archivos (MP3, M4A, FLAC, OGG, Opus y WAV). Mucha música comercial no está en esas fuentes: el buscador la encuentra, avisa antes de pulsar de que solo suena fuera y la abre en su servicio. Al importar una lista pública de Spotify, Deezer o Apple Music, DisCol te dice qué encontró y qué no.

Tiene mezclas para cada hora, páginas de artista y álbum, listas, letra sincronizada, karaoke, modo cine, ecualizador, resumen del mes, mini reproductor flotante y música con amigos. Lily, el personaje que baila según el género, se puede dejar quieta o esconder.

El sonido va en un proceso aparte, `lily-engine.exe`, que solo existe mientras usas la música y se cierra tras cinco minutos en silencio.

## A tu manera

- **Fondos en movimiento**: 21 vídeos en bucle con el instalador, y puedes poner los tuyos. No están en este repositorio: si compilas DisCol, la galería sale vacía hasta que dejes un paquete en la carpeta `fondos`, junto a `DisCol.exe`.
- **Inicio con widgets**: reloj, clima, música, amigos, menciones y notas.
- **Cristal, barra lateral flotante, vista previa de chats y pantalla de bloqueo con PIN**. Cada cosa tiene su apartado en Ajustes y se puede apagar.

## Privacidad

- DisCol no recoge datos ni tiene servidor propio: habla directamente con Discord, salvo al abrir enlaces o vídeos de otras webs y en los casos de abajo.
- La sesión se guarda en el Administrador de credenciales de Windows. La contraseña no pasa por DisCol.
- Si un archivo pesa más de lo que Discord permite, DisCol pregunta si lo subes a [Litterbox](https://litterbox.catbox.moe), un servicio ajeno: cualquiera con el enlace puede verlo y se borra a las 72 horas.
- Para avisar de versiones nuevas, DisCol mira en GitHub al abrirse y cada 6 horas. GitHub ve tu IP, como al visitar cualquier web; no se envía nada de tu cuenta. Se apaga en Ajustes > Actualizador. Solo se aceptan versiones firmadas y nada se instala sin que pulses «Actualizar».
- Traducir un mensaje lo envía a un servicio externo; DisCol pide permiso antes.
- LilyMusic solo se conecta cuando la usas: a la fuente de cada canción (Audius, Internet Archive, Wikimedia Commons, Funkwhale, Radio Browser y sus emisoras, Jamendo), a los catálogos públicos para buscar (MusicBrainz, ListenBrainz, Cover Art Archive, Wikidata y Apple Music; les llega lo que buscas, a Apple también tu país, y se apagan en Ajustes), a [LRCLIB](https://lrclib.net) para la letra, y a Spotify, Deezer o Apple Music solo si pegas el enlace de una lista. Ajustes > LilyMusic enseña con quién ha hablado. El historial se queda en tu equipo y se borra con un botón.
- Compartir lo que escuchas viene apagado. Las tarjetas, listas y encuestas de música se preparan en el editor o al pulsar su botón: DisCol no envía nada por su cuenta.
- El clima viene apagado. Si pones una ciudad, DisCol la pide a [Open-Meteo](https://open-meteo.com); no usa tu ubicación ni tu cuenta.
- La pantalla de bloqueo tapa la ventana, pero no cifra nada en el equipo. Del PIN solo se guarda su huella.
- La tienda de plugins se descarga de este repositorio en GitHub, con catálogo firmado. Los fondos vienen en el instalador: no se descarga ninguno.

## Compilar

Hace falta:

- Windows 10 u 11 de 64 bits.
- Rust estable (`winget install Rustlang.Rustup`).
- Visual Studio Build Tools con «Desarrollo para el escritorio con C++».
- CMake en el PATH (`winget install Kitware.CMake`).
- Unos 9 GB de RAM libres para la versión final.

```powershell
powershell -ExecutionPolicy Bypass -File tools\build-video-helper.ps1
```

Quedan en `target\release`: `app.exe` (la app), `dl-video-helper.exe` (vídeo y página de inicio de sesión) y `lily-engine.exe` (el motor de música). Tienen que ir juntos y ser de la misma compilación: la app solo abre el auxiliar cuya huella lleva dentro.

Para crear el instalador (`dist\`), con Inno Setup 6 (`winget install JRSoftware.InnoSetup`):

```powershell
powershell -ExecutionPolicy Bypass -File tools\crear-instalador.ps1
```

## Pruebas

```powershell
cargo test --workspace
cargo test --manifest-path crates\video-helper\Cargo.toml
```

Si cambias textos de la interfaz, `tools/idiomas/README.md` explica cómo mantener las traducciones.

## Carpetas

| Carpeta | Qué contiene |
|---|---|
| `crates/core` | API, gateway y almacén de datos de Discord |
| `crates/app` | Ventanas (`ui/*.slint`), red y lógica de la app |
| `crates/lily-engine` | Motor de música, en su propio proceso |
| `crates/lily-proto` | Lo que se dicen la app y el motor |
| `crates/voice` | Voz y cifrado de llamadas |
| `crates/video-helper` | Proceso aparte para vídeo, compartir pantalla e inicio de sesión |
| `spikes/video` | Vídeos de prueba que usan los tests |
| `plugins-ejemplo` | Plugins de muestra |
| `vendor` | Librerías de terceros modificadas, con sus propias licencias |

## Licencia

Copyright © 2026 Drakco_L. DisCol es software libre bajo la [GPL-3.0](LICENSE): puedes usarlo, estudiarlo y cambiarlo, y si repartes tu versión tienes que publicar también su código.

Las librerías de terceros conservan sus licencias: ver [LICENCIAS-TERCEROS.txt](LICENCIAS-TERCEROS.txt). «Discord» es una marca de Discord Inc.
