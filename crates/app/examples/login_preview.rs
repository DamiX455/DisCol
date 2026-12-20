slint::include_modules!();

fn main() {
    let w = LoginWindow::new().unwrap();
    // `DL_MOCK_IDIOMA`: la carpeta de `lang/` (en, pt-BR); si no, español.
    let lang = std::env::var("DL_MOCK_IDIOMA").unwrap_or_default();
    slint::select_bundled_translation(&lang).unwrap();
    w.run().unwrap();
}
