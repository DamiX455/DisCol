//! LilyMusic sin ventanas: el trato con `lily-engine.exe`, la letra, los
//! fotogramas de Lily y lo que hace, y la música con amigos. Todo lo que se
//! puede probar sin abrir DisCol vive aquí.

pub mod client;
pub mod follow;
pub mod friends;
pub mod guess;
pub mod lily;
mod lyrics;
pub mod pack;
pub mod poster;

pub use lily_proto as proto;
pub use lyrics::*;

/// `3:07`, o `1:02:09` cuando pasa de una hora.
pub fn clock(ms: u64) -> String {
    let s = ms / 1000;
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Dónde va la canción ahora, desde el último aviso del motor.
pub fn position(pos_ms: u64, dur_ms: u64, playing: bool, speed: f32, elapsed_ms: u64) -> u64 {
    let moved = if playing {
        (elapsed_ms as f64 * f64::from(speed.clamp(0.5, 2.))) as u64
    } else {
        0
    };
    let at = pos_ms.saturating_add(moved);
    if dur_ms > 0 { at.min(dur_ms) } else { at }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_reads_like_a_player() {
        assert_eq!(
            [0, 9_999, 187_000, 3_729_000].map(clock),
            ["0:00", "0:09", "3:07", "1:02:09"]
        );
    }

    #[test]
    fn position_moves_only_while_playing() {
        assert_eq!(position(1000, 9000, true, 1., 500), 1500);
        assert_eq!(position(1000, 9000, true, 2., 500), 2000);
        assert_eq!(position(1000, 9000, false, 1., 500), 1000);
        assert_eq!(position(8900, 9000, true, 1., 500), 9000);
        // Una emisora no tiene final.
        assert_eq!(position(8900, 0, true, 1., 500), 9400);
    }
}
