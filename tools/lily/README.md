# Reconstruir Lily

Requiere Windows PowerShell, Blender 5.3 con EEVEE y Python 3 con Pillow y soporte WebP. Desde la raíz del worktree ejecutar

```powershell
./tools/lily/build.ps1
```

El lanzador busca Blender en `~/Downloads/blender-5.3*/`, espera cada proceso en prioridad Idle y usa parámetros de fábrica en segundo plano. Ejecutar sin otra instancia de Blender. Por defecto deja las fuentes de la escena en `../../DisCol-Material/lily`, los PNG y hojas en `../t19-lily-pruebas` y los ocho paquetes en `crates/app/res/lily`. Los destinos relativos anteriores parten de la raíz del worktree. El proceso reemplaza los resultados con los mismos nombres.

## Reconstrucción parcial y revisión

```powershell
$p = '../t19-lily-pruebas'
./tools/lily/render.ps1 base
python tools/lily/pack.py $p 44 base
./tools/lily/render.ps1 verify
./tools/lily/render.ps1 views
./tools/lily/render.ps1 portrait
python tools/lily/compare.py $p
./tools/lily/render.ps1 qa
python tools/lily/sheet.py $p base 'baila*.png' 12 112
python tools/lily/review.py $p
python tools/lily/pack.py $p 44 base+
python tools/lily/preview.py $p
python tools/lily/test_pack.py
```

El modo `base` escribe la escena editable con acciones independientes, los PNG y `clips.json`. Cada nombre de traje o extra vuelve a construir la escena con su geometría y materiales. El prefijo `dance-` limita el render a los tres bailes. Para un paquete provisional sin extras usar `base` en el empaquetador. El paquete definitivo `base+` requiere las seis variantes renderizadas. Para comparar se necesita la lámina del usuario en la carpeta de pruebas. El modo `views` muestra la pose de reposo desde cuatro ángulos. El modo `portrait` guarda cuatro expresiones a 1024 × 1024. `preview.py` lee el paquete base y genera `bailes.webp`, `siluetas.png`, `contraste.png` y `miradas.png`. La revisión automática `qa` usa las guías locales blender-asset-qa y blender-animation bajo `~/.codex/skills`.

La cámara es ortográfica y está ligeramente elevada. El material combina colores por vértice, luz direccional, una rampa tonal y oscurecimiento de bordes. El rig usa grupos rígidos, manos independientes y cinemática inversa de dos segmentos horneada en las piernas. El pie libre describe un arco, mientras el pie de apoyo acompaña el salto. La falda y los mechones llevan un desfase respecto de la cadera. Las medidas del script se multiplican por 0,002 para pasar a metros. El modo sentado sustituye la falda de pie por otra modelada sobre las rodillas. Para reproducir las acciones en Blender se selecciona Lily en el editor de acciones y se ajusta el rango a la duración de la acción menos la clave de cierre. La acción de mirada conserva sus nueve poses.

El render intermedio a 512 × 768 se reduce con Lanczos. Se añade un contorno de un píxel del color local oscurecido antes de reducir a 256 × 384. El alfa se cuantiza en cinco niveles. Los bloques WebP idénticos se comparten dentro del mismo archivo. Véase `crates/app/res/lily/FORMATO.md` para el lector.
