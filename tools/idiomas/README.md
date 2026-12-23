# Idiomas de DisCol

Para proponer una corrección, sigue la [guía de contribución](../../.github/CONTRIBUTING.md).

La interfaz se escribe en español y se traduce al inglés y al portugués de
Brasil. Esta herramienta marca los textos, los reúne y genera lo que va dentro
del ejecutable. Solo hace falta Python 3 (y `rustfmt`, que viene con Rust).

## Después de una fusión o de escribir textos nuevos

```
python tools/idiomas/idiomas.py marca       # marca los .slint y .rs, y regenera
python tools/idiomas/idiomas.py faltan      # lo que falta, listo para copiar
```

1. Pasa `marca`. Se puede repetir: lo ya marcado no cambia.
2. Copia al final de `catalogo.tsv` las líneas de `faltan` y escribe el inglés y
   el portugués detrás de cada tabulador. Borra las que salgan como «sobra».
3. Pasa `marca` otra vez. Tiene que acabar con «0 errores».
4. `python tools/idiomas/idiomas.py comprueba` no escribe nada y devuelve 1 si
   algo falta, sobra, no cuadra o no está al día.

Si en la fusión hay conflicto en `lang/*.po` o en `idioma_tabla.rs`, quédate con
cualquiera de los dos lados: `marca` los escribe de nuevo. En `catalogo.tsv`,
quédate con las líneas de los dos.

Pruebas de la herramienta: `python tools/idiomas/test_idiomas.py`.

## Qué genera

| Archivo | Para |
| --- | --- |
| `crates/app/lang/{en,pt-BR}/LC_MESSAGES/app.po` | los `@tr("…")` de los `.slint` (Slint los embebe) |
| `crates/core/src/idioma_tabla.rs` | los `t!("…")` y `tf!("… {} …", x)` de Rust |

No se editan a mano. El origen es `catalogo.tsv`: español, inglés y portugués
separados por tabuladores (`\n` es un salto de línea).

## Cómo escribir textos

- En `.slint`, el texto normal: `text: "Quedan " + n + " días"`. La herramienta lo
  deja en `@tr("Quedan {} días", n)`.
- En Rust, `"Cerrar"` pasa a `t!("Cerrar")` y `format!(…)` a `tf!(…)`. Un texto de una
  tabla constante se deja como está y se traduce al leerlo: `t!(fila.1)`; la
  tabla se apunta en `TABLAS` de `reglas.py`.
- Los huecos se conservan. Si en otro idioma van en otro orden, se numeran:
  `{1} de {0}`. Los espacios del principio y del final también se conservan.
- Nada de comparar con un texto visible (`if titulo == "Cerrar"`): cambia con el
  idioma.
- Un texto que Rust deja escrito en la ventana y sigue a la vista con Ajustes
  abierto se vuelve a escribir en `rewrite`, en `crates/app/src/ui/idioma.rs`.
- Lo que la herramienta no sabe si se lee sale como «por revisar». Se resuelve
  en `reglas.py`: `VISIBLES`/`OCULTAS` (propiedades), `IGUALES` (nombres propios),
  `PALABRAS` y `CADENAS_OCULTAS` (textos sueltos de un archivo).
