fn main() {
    // app.slint reexporta LoginWindow, así que un solo archivo genera las dos ventanas.
    // Las traducciones (tools/idiomas) van dentro del exe; sin el nombre del
    // componente como contexto, un texto se traduce una sola vez.
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations("lang")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).expect("compile slint");
    sound_bank();
    wallpapers();
    helper_hash();
    windows_manifest();
    exe_icon();
}

/// Icono de DisCol en el exe (Explorador, barra de tareas, Alt+Tab).
fn exe_icon() {
    let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("res/discol.ico");
    println!("cargo::rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon(&ico.to_string_lossy());
    if let Err(e) = res.compile() {
        println!("cargo::warning=icono no embebido: {e}");
    }
}

/// Manifest de Windows embebido en app.exe y en los ejemplos (app_mock
/// mide la RAM con él): el montón de segmentos (Windows 10 2004+) en vez
/// del montón NT. Devuelve al sistema la memoria libre que el NT retiene
/// tras los picos: unos 3 MB menos de memoria privada con app_mock y más
/// con una cuenta real (tools/medir-fases.ps1). Las pruebas no lo usan.
fn windows_manifest() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("res/discol.manifest");
    println!("cargo::rerun-if-changed={}", manifest.display());
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for kind in ["bins", "examples"] {
        println!("cargo::rustc-link-arg-{kind}=/MANIFEST:EMBED");
        println!(
            "cargo::rustc-link-arg-{kind}=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}

/// E11: la huella de `dl-video-helper.exe` que escribe
/// `tools/build-video-helper.ps1` en `target/<perfil>/`, embebida en app.exe.
/// Se vigila solo si existe; al aparecer, el script cambia DL_HELPER_REHASH.
fn helper_hash() {
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let file = dir
        .join("../../target")
        .join(&profile)
        .join("dl-video-helper.sha256");
    let text = std::fs::read_to_string(&file).ok();
    // Watched only while it exists: Cargo takes a missing watched path as
    // always stale and would rebuild the app on every build (review M3).
    // When the file first appears, tools/build-video-helper.ps1 changes
    // DL_HELPER_REHASH, which reruns this script.
    if text.is_some() {
        println!("cargo::rerun-if-changed={}", file.display());
    }
    println!("cargo::rerun-if-env-changed=DL_HELPER_REHASH");
    let hex = text
        .map(|t| t.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        println!("cargo::rustc-env=DL_HELPER_SHA256={hex}");
    }
}

include!("src/sound_names.rs");

/// Solo incluye los WAV entregados. El resto conserva el sonido de reserva.
fn sound_bank() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/sonidos");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    println!("cargo::rerun-if-changed=src/sound_names.rs");
    println!("cargo::rerun-if-changed={}", root.display());
    let mut code = String::from("[");
    for name in NAMES {
        let path = root.join(format!("{name}.wav"));
        if path
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
        {
            code.push_str(&format!("Some(&include_bytes!({path:?})[..]),"));
        } else {
            code.push_str("None,");
        }
    }
    code.push(']');
    std::fs::write(out.join("sound_bank.rs"), code).expect("escribir el índice de sonidos");
}

/// Los fondos en vídeo, con su miniatura: todos los de la carpeta van dentro
/// del .exe (`src/animated_bg/catalog.rs`).
fn wallpapers() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("res/fondos");
    println!("cargo::rerun-if-changed={}", root.display());
    let mut code = String::from("&[");
    let mut videos: Vec<_> = std::fs::read_dir(&root)
        .expect("carpeta de fondos")
        .map(|e| e.expect("fondo").path())
        .filter(|p| p.extension().is_some_and(|e| e == "mp4"))
        .collect();
    videos.sort();
    for video in videos {
        let (id, thumb) = (
            video.file_stem().unwrap().to_string_lossy(),
            video.with_extension("jpg"),
        );
        code.push_str(&format!(
            "({id:?}, include_bytes!({video:?}), include_bytes!({thumb:?})),"
        ));
    }
    code.push(']');
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("fondos.rs"), code).expect("escribir el índice de fondos");
}
