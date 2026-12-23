# Traducir DisCol

1. Abre una rama y edita [el catálogo](../tools/idiomas/catalogo.tsv) en UTF-8. Cada fila lleva la clave en español, el inglés y el portugués de Brasil, separados por tabuladores.
2. Conserva la clave, los espacios exteriores, los saltos escritos como `\n` y los marcadores. Para cambiar el orden de dos valores usa `{1}` y `{0}`. Completa ambos idiomas.
3. Ejecuta desde la raíz `python tools/idiomas/idiomas.py marca` y después `python tools/idiomas/idiomas.py comprueba`. Incluye los archivos generados en la propuesta.
4. Describe la pantalla y el motivo. Evita capturas con conversaciones, nombres o identificadores.

Consulta [la guía de idiomas](../tools/idiomas/README.md) para añadir textos o resolver conflictos.
