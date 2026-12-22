import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

import numpy as np
from PIL import Image

spec = importlib.util.spec_from_file_location("galeria", Path(__file__).with_name("galeria-fondos.py"))
galeria = importlib.util.module_from_spec(spec)
spec.loader.exec_module(galeria)


class Galeria(unittest.TestCase):
    def test_nombres(self):
        nombres = ["fondo-18.png", "fondo-1.png", "fondo-2.png", "fondo-103.png",
                   "otro.png", "fondo-01.png", "fondo-0.png", "fondo-2.png.bak",
                   "fondo--2.png", "fondo-2a.png", "fondo-3.jpg", "fondo-４.png"]
        with patch.object(Path, "iterdir", return_value=map(Path, nombres)), \
             patch.object(Path, "is_file", return_value=True):
            self.assertEqual([i for i, _ in galeria.fuentes(Path())], [1, 2, 18, 103])

    def test_vertical_entera_y_sin_costuras(self):
        for ancho, alto in [(736, 1308), (1164, 2048)]:
            original = Image.new("RGB", (ancho, alto), (12, 17, 22))
            original.paste("red", (0, 0, ancho, 40))
            original.paste("blue", (0, alto - 40, ancho, alto))
            esperado = original.resize((round(ancho * 450 / alto), 450), Image.Resampling.LANCZOS)
            with patch.object(Image, "open", return_value=original):
                img = galeria.componer("vertical.png")
            self.assertEqual(img.shape, (450, 800, 3))
            x = round((800 - esperado.width) * 0.78)
            fin = x + esperado.width
            np.testing.assert_allclose(img[:, x:fin], np.asarray(esperado) / 255, atol=1e-6)
            np.testing.assert_array_equal(img[:, x - 1], img[:, x])
            np.testing.assert_array_equal(img[:, fin], img[:, fin - 1])
            self.assertGreater(img[225, 0, 0], 0)

    def test_bucle(self):
        cuadro = galeria.animar(np.full((54, 96, 3), 0.2, np.float32), 16)
        np.testing.assert_allclose(cuadro(0), cuadro(1), atol=1e-6)
        self.assertFalse(np.array_equal(cuadro(0), cuadro(0.5)))


if __name__ == "__main__":
    unittest.main()
