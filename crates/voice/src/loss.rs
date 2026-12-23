//! Pérdida de paquetes de lo que recibimos, por huecos en la secuencia RTP.
//! Unos bytes por participante y una ventana fija de 10 s para la llamada.

/// Un salto mayor (10 s de tramas de 20 ms) es otro comienzo, no pérdida:
/// el emisor reinició su secuencia o dejamos de recibirlo a propósito.
const MAX_GAP: u16 = 500;

/// Cuenta de un SSRC desde la última lectura.
#[derive(Debug, Default)]
pub struct SeqLoss {
    newest: Option<u16>,
    /// Bit n: llegó `newest - n` (para no contar dos veces un duplicado).
    seen: u64,
    expected: u32,
    received: u32,
}

impl SeqLoss {
    /// Llegó (autenticado) el paquete `seq`.
    pub fn on_packet(&mut self, seq: u16) {
        let Some(newest) = self.newest else {
            return self.restart(seq);
        };
        let ahead = seq.wrapping_sub(newest) as i16;
        if ahead.unsigned_abs() > MAX_GAP {
            return self.restart(seq);
        }
        if ahead > 0 {
            self.seen = self.seen.checked_shl(ahead as u32).unwrap_or(0) | 1;
            self.newest = Some(seq);
            self.expected = self.expected.saturating_add(ahead as u32);
            self.received = self.received.saturating_add(1);
        } else if let Some(bit) = 1u64.checked_shl(u32::from(ahead.unsigned_abs())) {
            // Desordenado pero llegó: rellena su hueco una sola vez.
            if self.seen & bit == 0 {
                self.seen |= bit;
                self.received = self.received.saturating_add(1);
            }
        }
    }

    fn restart(&mut self, seq: u16) {
        self.newest = Some(seq);
        // Lo anterior al comienzo no se esperaba: no puede rellenar nada.
        self.seen = u64::MAX;
        self.expected = self.expected.saturating_add(1);
        self.received = self.received.saturating_add(1);
    }

    /// (esperados, recibidos) desde la última vez.
    pub fn take(&mut self) -> (u32, u32) {
        (
            std::mem::take(&mut self.expected),
            std::mem::take(&mut self.received),
        )
    }
}

/// Los últimos 10 s de toda la llamada, un hueco por segundo.
#[derive(Debug, Default)]
pub struct LossWindow {
    seconds: [(u32, u32); 10],
    next: usize,
}

impl LossWindow {
    pub fn push(&mut self, expected: u32, received: u32) {
        self.seconds[self.next] = (expected, received);
        self.next = (self.next + 1) % self.seconds.len();
    }

    /// Pérdida en tanto por mil, o `None` si no se esperaba nada (nadie
    /// habló): sin datos no se inventa un 0 %.
    pub fn permille(&self) -> Option<u32> {
        let (expected, received) = self.seconds.iter().fold((0u64, 0u64), |(e, r), s| {
            (e + u64::from(s.0), r + u64::from(s.1))
        });
        (expected > 0).then(|| (expected.saturating_sub(received) * 1000 / expected) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(seqs: impl IntoIterator<Item = u16>) -> (u32, u32) {
        let mut l = SeqLoss::default();
        seqs.into_iter().for_each(|s| l.on_packet(s));
        l.take()
    }

    #[test]
    fn gaps_count_also_across_the_wrap() {
        assert_eq!(counts(0..100), (100, 100));
        assert_eq!(counts((0..100).filter(|s| s % 10 != 5)), (100, 90));
        assert_eq!(counts([65534, 65535, 1, 2]), (5, 4));
    }

    #[test]
    fn late_fills_its_gap_once_and_duplicates_do_not_count() {
        assert_eq!(counts([10, 12, 11, 13]), (4, 4));
        assert_eq!(counts([10, 12, 12, 11, 11, 13]), (4, 4));
        // Anterior al primero: no se esperaba.
        assert_eq!(counts([10, 9, 11]), (2, 2));
    }

    #[test]
    fn a_big_jump_is_a_restart() {
        assert_eq!(counts([1, 2, 30_000, 30_001]), (4, 4));
    }

    #[test]
    fn large_packet_counts_do_not_wrap() {
        let mut loss = SeqLoss {
            expected: u32::MAX - 2,
            received: u32::MAX - 2,
            ..SeqLoss::default()
        };
        for seq in [1, 3, 2, 1000] {
            loss.on_packet(seq);
        }
        assert_eq!(loss.take(), (u32::MAX, u32::MAX));
        let mut w = LossWindow::default();
        w.push(5_000_000, 0);
        assert_eq!(w.permille(), Some(1000));
        w.push(u32::MAX, 0);
        assert_eq!(w.permille(), Some(1000));
    }

    #[test]
    fn window_slides_and_needs_data() {
        let mut w = LossWindow::default();
        assert_eq!(w.permille(), None);
        w.push(50, 45);
        assert_eq!(w.permille(), Some(100));
        w.push(50, 50);
        assert_eq!(w.permille(), Some(50));
        // Un paquete tardío contado en el segundo siguiente no da negativo.
        w.push(0, 6);
        assert_eq!(w.permille(), Some(0));
        (0..10).for_each(|_| w.push(0, 0));
        assert_eq!(w.permille(), None);
    }
}
