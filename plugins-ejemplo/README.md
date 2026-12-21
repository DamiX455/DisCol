# Plugins declarativos para DisCol

Abre Ajustes con Ctrl+, y entra en Plugins. Usa **Instalar archivo** con `rust.json` o **Carpeta** con `saludo/`. Revisa el permiso y la acción descritos en la tarjeta antes de activar el interruptor. El engranaje permite desinstalar. DisCol guarda una copia validada del manifiesto en `%LOCALAPPDATA%\DiscordLigero\plugins.json`. Puedes retirar los archivos originales después de instalar.

| Ejemplo | Permiso | Resultado |
|---|---|---|
| Saludo | `command` | Al enviar exactamente `/buenas`, envía el saludo indicado en el manifiesto. |
| MarcarRust | `row` | Añade la etiqueta «Rust» al nombre del autor si el mensaje contiene esa palabra. Solo afecta a la vista local. |

## Formato

Usa JSON UTF-8 de hasta 8 KiB con los cinco campos de los ejemplos. Una carpeta debe incluir `manifest.json`. El nombre acepta hasta 40 letras ASCII, números, guiones y guiones bajos. Se admiten 16 instalaciones simultáneas.

Cada manifiesto declara un solo permiso y un solo gancho del mismo nombre. El comando empieza con `/`. Su respuesta es fija, de hasta 128 bytes y sin `@` ni `<`. La búsqueda en filas distingue mayúsculas y usa una cadena literal de hasta 128 bytes. La etiqueta admite hasta 32 bytes. No hay expresiones regulares, código ejecutable, acceso al sistema de archivos ni permisos de red. Las operaciones desconocidas se rechazan.

Las copias de seguridad importadas dejan desactivados los plugins externos para que puedas revisar sus acciones.

## Acciones opcionales del chat

- **MessageClickActions** abre el editor con doble clic en un mensaje propio o prepara una respuesta al de otra persona. No envía nada.
- **BetterRoleDot** ajusta el tamaño del punto de color del rol y permite teñir las etiquetas del perfil.
- **FriendsSince** muestra la fecha de amistad si Discord la facilita. Se oculta en modo streamer.
- **WhoReacted** consulta a Discord al hacer clic derecho en una reacción. Muestra los primeros nombres según el límite configurado, hasta diez.
- **ReverseImageSearch** añade una acción al menú de mensajes que contienen únicamente una URL HTTPS de imagen sin parámetros. Al pulsarla, el navegador comparte esa URL con Google Lens o TinEye. Evita usarla con enlaces privados.

## Tienda firmada

En Ajustes › Plugins › Tienda puedes consultar el catálogo incluido sin conectarte. **Actualizar catálogo** descarga de GitHub el JSON y su firma. Solo se reemplaza la copia local si se verifica la firma Ed25519 y todas las fichas son válidas. La caché guarda un catálogo de hasta 64 KiB más la firma. Al salir de la tienda se descarta el resultado de cualquier descarga pendiente.

Instalar un nativo activa el código de Rust incluido en DisCol. Sus opciones están en **Todos**. Para actualizar ese código se necesita una nueva versión de DisCol. Los manifiestos se descargan solo al instalarlos o actualizarlos y quedan desactivados hasta que revises su acción. Los temas solo cambian colores y admiten hasta 64 KiB. Desinstalar un tema recupera la paleta anterior. Guardar colores manualmente sustituye el tema.

### Mantenimiento del catálogo

1. Actualiza las fichas en `catalogo-plugins/catalogo.json`. Cada descarga apunta a un archivo relativo a `plugins-ejemplo/`. Usa UTF-8 y finales de línea LF. Los nativos no tienen archivo descargable. Su campo `fuente` identifica el módulo Rust de referencia y `sha256` corresponde a los bytes de ese archivo. Vuelve a firmar tras modificarlo, incluso si solo cambió el formato o se marcaron traducciones.
2. Desde la raíz, ejecuta `cargo run --manifest-path tools/firmar/Cargo.toml -- catalogo` en el equipo de firma. Recalcula SHA-256, firma los bytes exactos del JSON y deja la firma y la clave pública en Base64 junto al catálogo. No publica nada.
3. Verifica las pruebas de `plugins::store` antes de distribuir los cambios. Conserva juntos el catálogo, la firma y los archivos a los que apunta. Cualquier cambio de bytes requiere firmar de nuevo.

La clave privada de catálogo se guarda en el Administrador de credenciales de Windows, en `catalogo.discol`. Es independiente del actualizador. En la creación inicial se genera si faltan tanto la credencial como la clave pública. Si ya existe una clave pública, la herramienta rechaza el cambio de identidad. Una rotación requiere distribuir una nueva versión de la aplicación con la nueva clave de confianza.
