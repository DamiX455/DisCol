//! Nombres con estilo y letras de la app.
//!
//! `prepare` convierte un nombre en una máscara con distancias al borde y
//! `Prepared::paint` la pinta en la CPU con el material del estilo en un
//! instante. Aquí no hay temporizadores ni cachés: eso es de la app.

mod glyphs;
mod noise;
mod paint;
mod shape;
mod sparks;

pub use glyphs::{AppFont, sample, split};
pub use shape::{Prepared, prepare};

/// Estilos de nombre. El número es lo que se guarda y lo que usa la interfaz
/// (0 = sin estilo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Style {
    Eclipse = 1,
    Void,
    Horizon,
    Ashes,
    Storm,
    Blade,
    Static,
    Phantom,
}

impl Style {
    pub const ALL: [Style; 8] = [
        Style::Eclipse,
        Style::Void,
        Style::Horizon,
        Style::Ashes,
        Style::Storm,
        Style::Blade,
        Style::Static,
        Style::Phantom,
    ];

    pub fn from_id(id: i32) -> Option<Style> {
        Style::ALL.into_iter().find(|s| *s as i32 == id)
    }

    /// Nombre a la vista y, en minúsculas, clave del archivo de ajustes.
    pub fn label(self) -> &'static str {
        match self {
            Style::Eclipse => "Eclipse",
            Style::Void => "Void",
            Style::Horizon => "Horizon",
            Style::Ashes => "Ashes",
            Style::Storm => "Storm",
            Style::Blade => "Blade",
            Style::Static => "Static",
            Style::Phantom => "Phantom",
        }
    }

    pub fn from_key(key: &str) -> Option<Style> {
        Style::ALL
            .into_iter()
            .find(|s| s.label().eq_ignore_ascii_case(key))
    }
}

/// Imagen RGBA con el color ya multiplicado por el alfa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}
