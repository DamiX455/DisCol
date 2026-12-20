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
