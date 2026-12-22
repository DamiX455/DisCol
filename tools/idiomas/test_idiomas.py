"""Pruebas de la herramienta: python tools/idiomas/test_idiomas.py"""

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import idiomas
import marca_rust
import marca_slint
import reglas

SLINT = 'component A { Text { text: "Cerrar"; } Text { text: "Quedan " + n + " días"; } }\n'
RUST = 'fn f(n: u32) -> String {\n    format!("Hay {n} mensajes nuevos")\n}\n'
TABLA = {
    "Cerrar": ("Close", "Fechar"),
    "Quedan {} días": ("{} days left", "Faltam {} dias"),
    "Hay {} mensajes nuevos": ("{} new messages", "Há {} mensagens novas"),
}


class Herramienta(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.p = idiomas.Proyecto(self.tmp.name)
        for ruta, texto in {"crates/app/ui/a.slint": SLINT, "crates/app/src/a.rs": RUST}.items():
            idiomas.escribe(self.p.raiz / ruta, texto)
        self.catalogo(TABLA)

    def tearDown(self):
        self.tmp.cleanup()

    def catalogo(self, tabla):
        idiomas.escribe(self.p.catalogo, "".join("\t".join((k, *v)) + "\n" for k, v in tabla.items()))

    def errores(self):
        return "\n".join(idiomas.comprueba(self.p)[0])

    def test_marca_y_queda_al_dia(self):
        self.assertIn("sin marcar", self.errores())
        self.assertEqual(idiomas.marca(self.p)[0], [])
        self.assertIn('@tr("Quedan {} días", n)', idiomas.lee(self.p.raiz / "crates/app/ui/a.slint"))
        self.assertIn('tf!("Hay {} mensajes nuevos", n)', idiomas.lee(self.p.raiz / "crates/app/src/a.rs"))
        self.assertEqual(self.errores(), "")
        # Otra pasada no cambia nada.
        self.assertEqual(idiomas.marca_todo(self.p, escribir=False)[0], [])

    def test_detecta_lo_que_falta_sobra_o_no_cuadra(self):
        idiomas.marca(self.p)
        self.catalogo({k: v for k, v in TABLA.items() if k != "Cerrar"})
        self.assertIn("sin traducir «Cerrar»", self.errores())
        self.catalogo(TABLA | {"Cerrar": ("Close", "")})
        self.assertIn("falta pt-BR de «Cerrar»", self.errores())
        self.catalogo(TABLA | {"Abrir": ("Open", "Abrir")})
        self.assertIn("sobra «Abrir»", self.errores())
        self.catalogo(TABLA | {"Quedan {} días": ("days left", "Faltam {} dias")})
        self.assertIn("huecos distintos en en", self.errores())
        self.catalogo(TABLA | {"Cerrar": ("Shut", "Fechar")})
        self.assertIn("no está al día", self.errores())

    def test_no_toca_rutas_claves_ni_comparaciones(self):
        for s in ['Path { commands: "M 0 0 L 4 4"; }', 'x => { root.toggle("sound"); }',
                  'visible: root.kind == "Cerrar";', 'Text { text: @tr("Cerrar"); }']:
            s = "component A { " + s + " }"
            self.assertEqual(marca_slint.marca(s, reglas.Slint), (s, []))
        for s in ['const A: &str = "https://discord.com/api";', 'eprintln!("no se pudo abrir");',
                  '#[test]\nfn f() { assert_eq!(x, "Cerrar sesión"); }', 't!("Cerrar sesión")']:
            s = "fn g() { " + s + " }"
            self.assertEqual(marca_rust.marca(s, "app/src/a.rs", reglas.Rust, set()), (s, []))

    def test_no_traduce_fuentes_diccionarios_ni_identificadores(self):
        for archivo, s in [
            ("ui/visual.rs", 'const FONTS: &[&str] = &["Inter", "Cascadia Code"];'),
            ("spell.rs", 'fn f() { let words = "agora amanhã aniversário"; }'),
            ("ui/social.rs", 'fn f() { format!("apodos-{owner}.json") }'),
            ("music/session.rs", 'fn f() { format!("spotify:{}:{}", a, b) }'),
            ("plugins/gallery.rs", 'fn f() { format!("fondo-{id}-{}.bucle", n) }'),
        ]:
            self.assertEqual(marca_rust.marca(s, "app/src/" + archivo, reglas.Rust, set()), (s, []))

    def test_palabra_corta_entre_huecos(self):
        self.assertEqual(
            marca_rust.marca('fn f() { x(format!("{a} y {b}")); }', "app/src/a.rs", reglas.Rust, set()),
            ('fn f() { x(tf!("{} y {}", a, b)); }', []))

    def test_avisa_si_un_slint_compara_con_un_texto_de_rust(self):
        idiomas.escribe(self.p.raiz / "crates/app/src/a.rs", 'fn f() { x(t!("Cerrar")); }\n')
        idiomas.escribe(self.p.raiz / "crates/app/ui/a.slint", 'component A { visible: root.s == "Cerrar"; }\n')
        self.assertIn("compara con un texto traducido", self.errores())

    def test_orden_de_los_huecos(self):
        self.assertEqual(idiomas.huecos("{} y {} {{no}}"), idiomas.huecos("{1} e {0}"))


if __name__ == "__main__":
    unittest.main()
