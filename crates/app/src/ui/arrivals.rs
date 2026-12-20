//! Las filas del ListView se reciclan. Solo el primer montaje de un id
//! recién recibido puede animarse, durante una ventana breve sin temporizador.
use super::{AppWindow, Controller, lock};
use dl_core::store::Arrivals;
use slint::ComponentHandle;
use std::cell::Cell;
use std::time::{Duration, Instant};

pub(super) fn discard(c: &Controller, channel: Option<u64>) {
    if let Some(channel) = channel {
        lock(&c.store).take_arrivals(channel);
    }
    c.window
        .global::<crate::RowProbe>()
        .on_claim_live(|_| false);
}

fn claim(ids: &Cell<[u64; 8]>, id: &str, elapsed: Duration) -> bool {
    if elapsed > Duration::from_millis(200) {
        return false;
    }
    let Ok(id) = id.parse::<u64>() else {
        return false;
    };
    let mut pending = ids.get();
    let Some(slot) = pending.iter_mut().find(|v| **v == id && id != 0) else {
        return false;
    };
    *slot = 0;
    ids.set(pending);
    true
}

pub(super) fn present(window: &AppWindow, batch: Arrivals) {
    let theme = window.global::<crate::Theme>();
    if theme.get_reduce_motion() {
        return;
    }
    let probe = window.global::<crate::RowProbe>();
    if theme.get_enter_messages() && batch.messages[0] != 0 {
        let ids = Cell::new(batch.messages);
        let started = Instant::now();
        probe.on_claim_live(move |id| claim(&ids, id.as_str(), started.elapsed()));
    }
    if theme.get_bounce_reactions()
        && let Some((id, key)) = batch.reaction
    {
        probe.set_reaction_id(id.to_string().into());
        probe.set_reaction_key(key.as_str().into());
        probe.set_reaction_tick(probe.get_reaction_tick().wrapping_add(1));
    }
}

#[test]
fn live_claim_expires_and_cannot_repeat() {
    let ids = Cell::new([14, 15, 0, 0, 0, 0, 0, 0]);
    assert!(!claim(&ids, "0", Duration::ZERO));
    assert!(!claim(&ids, "pending:14", Duration::ZERO));
    assert!(claim(&ids, "14", Duration::ZERO));
    assert!(!claim(&ids, "14", Duration::ZERO));
    assert!(!claim(&ids, "15", Duration::from_millis(201)));
}
