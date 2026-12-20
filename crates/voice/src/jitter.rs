//! Ventana RTP de 200 ms por SSRC. El llamador decide cuándo empezar a
//! reproducir y llama a `pop` cada 20 ms. Al salir el participante se suelta
//! la instancia junto con su decodificador.

const CAPACITY: usize = 10;
const RESYNC_DISTANCE: u16 = 100;
pub const MAX_PAYLOAD: usize = 1500;

/// La carga se presta hasta la próxima operación sobre el búfer.
pub enum Playout<'a> {
    Frame {
        seq: u16,
        ts: u32,
        payload: &'a [u8],
    },
    /// Solo el sucesor inmediato puede contener FEC para esta pérdida.
    Lost { next: Option<&'a [u8]> },
}

struct Slot {
    ts: Option<u32>,
    payload: Vec<u8>,
}

pub struct JitterBuffer {
    // slots[0] corresponde a newest, slots[i] a newest - i (módulo 2^16).
    slots: [Slot; CAPACITY],
    newest: Option<u16>,
    // Última secuencia reproducida (incluido PLC) y último timestamp recibido en playout.
    played: Option<(u16, u32)>,
    // Dos secuencias tardías y lejanas. La tercera distinta confirma el reinicio.
    late: [Option<u16>; 2],
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| Slot {
                ts: None,
                payload: Vec::with_capacity(MAX_PAYLOAD),
            }),
            newest: None,
            played: None,
            late: [None; 2],
        }
    }

    // Tres paquetes tardíos y lejanos seguidos indican un reinicio del emisor.
    fn try_resync(&mut self, seq: u16, distance: u16) -> bool {
        if distance <= RESYNC_DISTANCE {
            self.late = [None; 2];
            return false;
        }
        if self.late.contains(&Some(seq)) {
            return false;
        }
        if self.late[0].is_none() {
            self.late = [self.late[1], Some(seq)];
            return false;
        }
        // Reutilizar las reservas y aceptar este paquete como inicio.
        for slot in &mut self.slots {
            slot.ts = None;
        }
        self.newest = None;
        self.played = None;
        true
    }

    /// Conserva las diez posiciones más recientes. Un duplicado nunca reemplaza
    /// la primera carga aceptada, aunque cambie su timestamp.
    pub fn push(&mut self, seq: u16, ts: u32, payload: &[u8]) -> bool {
        if payload.is_empty() || payload.len() > MAX_PAYLOAD {
            self.late = [None; 2];
            return false;
        }
        // Diferencias con signo para los dos contadores RTP, incluso al pasar
        // por cero. El timestamp descarta repeticiones de otra vuelta de seq.
        if let Some((last_seq, last_ts)) = self.played {
            let delta = seq.wrapping_sub(last_seq) as i16;
            let late = delta <= 0 || (ts.wrapping_sub(last_ts) as i32) < 0;
            if late && !self.try_resync(seq, delta.unsigned_abs()) {
                return false;
            }
        }
        self.late = [None; 2];

        let newest = self.newest.get_or_insert(seq);
        let advance = i32::from(seq.wrapping_sub(*newest) as i16);
        if advance <= -(CAPACITY as i32) {
            return false;
        }
        // Validar también contra las tramas aún en cola antes de desplazar
        // la ventana. Una secuencia posterior no puede retroceder en tiempo.
        for (i, slot) in self.slots.iter().enumerate() {
            if let Some(queued_ts) = slot.ts {
                let seq_delta = advance + i as i32;
                let ts_delta = ts.wrapping_sub(queued_ts) as i32;
                if seq_delta == 0 || (ts_delta != 0 && seq_delta.signum() != ts_delta.signum()) {
                    return false;
                }
            }
        }
        if advance > 0 {
            let shift = (advance as usize).min(CAPACITY);
            self.slots.rotate_right(shift);
            for slot in &mut self.slots[..shift] {
                slot.ts = None;
            }
            *newest = seq;
        }
        let Some(slot) = self.slots.get_mut(usize::from(newest.wrapping_sub(seq))) else {
            return false;
        };
        slot.ts = Some(ts);
        slot.payload.clear();
        slot.payload.extend_from_slice(payload);
        true
    }

    // Al desbordarse la ventana se retoma la trama más antigua disponible.
    fn next_index(&self) -> Option<usize> {
        let newest = self.newest?;
        if let Some((last, _)) = self.played {
            let index = usize::from(newest.wrapping_sub(last.wrapping_add(1)));
            if index < CAPACITY {
                return Some(index);
            }
        }
        self.slots.iter().rposition(|s| s.ts.is_some())
    }

    /// Carga del próximo intervalo, sin consumirla ni saltar pérdidas.
    pub fn peek(&self) -> Option<&[u8]> {
        let slot = &self.slots[self.next_index()?];
        slot.ts?;
        Some(&slot.payload)
    }

    /// Solo hay pérdida si ya llegó una trama posterior.
    pub fn pop(&mut self) -> Option<Playout<'_>> {
        let index = self.next_index()?;
        let seq = self.newest?.wrapping_sub(index as u16);
        if self.slots[index].ts.is_none() {
            self.played.as_mut()?.0 = seq;
            return Some(Playout::Lost { next: self.peek() });
        }
        let slot = &mut self.slots[index];
        let ts = slot.ts.take()?;
        self.played = Some((seq, ts));
        Some(Playout::Frame {
            seq,
            ts,
            payload: &slot.payload,
        })
    }
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new()
    }
}
