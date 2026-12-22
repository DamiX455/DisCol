# DisCol

Cliente de Discord para Windows escrito en Rust, hecho para gastar muy poca RAM: unos 9 MB recién abierto y sin navegador dentro. La interfaz usa Slint y se dibuja sin GPU. Está en español, inglés y portugués.

*Lightweight, unofficial Discord client for Windows, written in Rust. Around 9 MB of RAM when idle. Interface in Spanish, English and Portuguese.*

> **Aviso:** es un cliente no oficial. Discord prohíbe estos clientes en sus condiciones y puede bloquear la cuenta que los use. Úsalo bajo tu responsabilidad. DisCol no está afiliado a Discord Inc.

## Instalar

Descarga `DisCol-Instalador.exe` de la sección *Releases* y ábrelo. Necesita Windows 10 (2004) o posterior de 64 bits. El instalador no está firmado, así que Windows avisará de «editor desconocido».

Puedes entrar con correo y contraseña (en la página oficial de Discord, que se abre en una ventana aparte), con el código QR del móvil o con un token.

## DiscolFy (Spotify)

Spotify solo permite usar el Client ID incluido a 5 cuentas autorizadas. Si Spotify rechaza la tuya, crea tu propia app en [developer.spotify.com](https://developer.spotify.com/dashboard), con la redirección `http://127.0.0.1:8000/callback`, y pega su Client ID en DiscolFy > Avanzado. Spotify pide Premium para crear la app y para controlar la reproducción.

## Privacidad

- DisCol no recoge datos ni tiene servidor propio: habla directamente con Discord, salvo al abrir enlaces o vídeos de otras webs y en los casos de abajo.
- La sesión se guarda en el Administrador de credenciales de Windows. La contraseña no pasa por DisCol.
- Si un archivo pesa más de lo que Discord permite, DisCol pregunta si lo subes a [Litterbox](https://litterbox.catbox.moe), un servicio ajeno: cualquiera con el enlace puede verlo y se borra a las 72 horas.
- Para avisar de versiones nuevas, DisCol mira en GitHub al abrirse y cada 6 horas. GitHub ve tu IP, como al visitar cualquier web; no se envía nada de tu cuenta. Se apaga en Ajustes > Actualizador. Solo se aceptan versiones firmadas y nada se instala sin que pulses «Actualizar».
- Traducir un mensaje lo envía a un servicio externo; DisCol pide permiso antes.
- DiscolFy es opcional: si conectas Spotify, DisCol habla con Spotify y pide las letras a [LRCLIB](https://lrclib.net). La sesión de Spotify se guarda en el Administrador de credenciales de Windows.
- La tienda de plugins y la galería de fondos se descargan de este repositorio en GitHub, con catálogo firmado.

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

Quedan en `target\release`: `app.exe` (la app) y `dl-video-helper.exe` (vídeo y página de inicio de sesión). Tienen que ir juntos y ser de la misma compilación: la app solo abre el auxiliar cuya huella lleva dentro.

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
| `crates/voice` | Voz y cifrado de llamadas |
| `crates/video-helper` | Proceso aparte para vídeo, compartir pantalla e inicio de sesión |
| `spikes/video` | Vídeos de prueba que usan los tests |
| `plugins-ejemplo` | Plugins de muestra |
| `vendor` | Librerías de terceros modificadas, con sus propias licencias |

## Licencia

Copyright © 2026 Drakco_L. DisCol es software libre bajo la [GPL-3.0](LICENSE): puedes usarlo, estudiarlo y cambiarlo, y si repartes tu versión tienes que publicar también su código.

Las librerías de terceros conservan sus licencias: ver [LICENCIAS-TERCEROS.txt](LICENCIAS-TERCEROS.txt). «Discord» es una marca de Discord Inc.
