//! Medias en bits/s. El límite de salida se comprueba en cualquier segundo móvil.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
pub fn peak(mean: u32) -> u32 {
    mean + mean / 2
}

#[derive(Default)]
pub struct Window {
    packets: VecDeque<(Instant, usize)>,
    bytes: usize,
}
impl Window {
    pub fn allow(&mut self, now: Instant, len: usize, mean: u32) -> bool {
        while self
            .packets
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) >= Duration::from_secs(1))
        {
            self.bytes -= self.packets.pop_front().unwrap().1;
        }
        if self.packets.len() >= 256 || self.bytes + len > peak(mean) as usize / 8 {
            return false;
        }
        self.packets.push_back((now, len));
        self.bytes += len;
        true
    }
}
#[derive(Default)]
pub struct Adapt {
    score: i8,
}
impl Adapt {
    // Un informe por segundo. Dos malos para bajar, cinco buenos para recuperar.
    pub fn next(&mut self, target: u32, mean: u32, bad: bool) -> u32 {
        self.score = if bad {
            self.score.max(0) + 1
        } else {
            self.score.min(0) - 1
        };
        let value = match self.score {
            2 => {
                self.score = 0;
                target * 9 / 10
            }
            -5 => {
                self.score = 0;
                target + mean / 20
            }
            _ => target,
        };
        value.clamp(mean / 4, mean)
    }
}
// Juego conserva los fps. Dos umbrales evitan alternar de tamaño con cada ajuste.
pub fn reduce_game(small: bool, target: u32, mean: u32) -> bool {
    target * 100 < mean * if small { 95 } else { 85 }
}

pub fn overloaded(congested: bool, cost: Duration, interval: Duration) -> bool {
    congested || cost > interval.mul_f32(0.85)
}

pub fn due(text: bool, fresh: bool, elapsed: Duration) -> bool {
    !text || fresh || elapsed >= Duration::from_millis(195)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sliding_peak() {
        let t = Instant::now();
        let mut w = Window::default();
        assert_eq!(peak(6_000_000), 9_000_000);
        assert!(w.allow(t, 1125000, 6000000));
        assert!(!w.allow(t + Duration::from_millis(999), 1, 6000000));
        assert!(w.allow(t + Duration::from_secs(1), 1, 6000000));
    }
    #[test]
    fn hysteresis() {
        let tick = Duration::from_millis(16);
        assert!(overloaded(true, Duration::ZERO, tick));
        assert!(overloaded(false, tick, tick));
        assert!(!overloaded(false, tick / 2, tick));
        let mut a = Adapt::default();
        let mut b = 6000;
        for bad in [true, false, true] {
            assert_eq!(a.next(b, 6000, bad), b);
        }
        b = a.next(b, 6000, true);
        assert_eq!(b, 5400);
        for _ in 0..100 {
            b = a.next(b, 6000, true);
        }
        assert_eq!(b, 1500);
        for _ in 0..100 {
            b = a.next(b, 6000, false);
        }
        assert_eq!(b, 6000);
    }
    #[test]
    fn game_preserves_cadence() {
        assert!(reduce_game(false, 4800, 6000));
        assert!(reduce_game(true, 5400, 6000));
        assert!(!reduce_game(false, 5400, 6000));
        assert!(!reduce_game(true, 6000, 6000));
    }
    #[test]
    fn text_idle() {
        assert!(!due(true, false, Duration::from_millis(33)));
        assert!(due(true, false, Duration::from_millis(200)));
        assert!(due(true, true, Duration::ZERO));
    }
}
