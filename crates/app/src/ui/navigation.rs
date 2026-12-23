//! Historial local a la conversación. Al intercambiar paneles viaja con State.
use super::{Controller, ElementState, KeyCode, PhysicalKey, RowData, WindowEvent, menu, panes};
use slint::winit_030::winit::event::MouseButton;
use slint::{ComponentHandle, TimerMode};
use std::rc::Rc;
use std::time::Duration;

const LIMIT: usize = 50;

#[derive(Default)]
pub(super) struct History {
    ids: Vec<u64>,
    cursor: usize,
}

impl History {
    pub(super) fn visit(&mut self, id: u64) {
        if self.ids.get(self.cursor) == Some(&id) {
            return;
        }
        self.ids.truncate(self.cursor + 1);
        self.ids.retain(|&old| old != id);
        if self.ids.len() == LIMIT {
            self.ids.remove(0);
        }
        self.cursor = self.ids.len();
        self.ids.push(id);
    }

    pub(super) fn step(
        &mut self,
        forward: bool,
        mut allowed: impl FnMut(u64) -> bool,
    ) -> Option<u64> {
        // El otro panel puede dejar libre un destino. Saltarlo ahora conserva
        // la posibilidad de volver a él sin alterar la rama de avance.
        let mut index = self.cursor;
        loop {
            index = if forward {
                index + 1
            } else {
                index.checked_sub(1)?
            };
            let id = *self.ids.get(index)?;
            if allowed(id) {
                self.cursor = index;
                return Some(id);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Input {
    alt: bool,
}

impl Input {
    pub(super) fn handle(&mut self, c: &Rc<Controller>, event: &WindowEvent) -> bool {
        let forward = match event {
            WindowEvent::Focused(false) => {
                self.alt = false;
                return false;
            }
            WindowEvent::ModifiersChanged(m) => {
                let m = m.state();
                self.alt = m.alt_key() && !m.control_key() && !m.shift_key() && !m.super_key();
                return false;
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if self.alt && event.state == ElementState::Pressed && !event.repeat => {
                match event.physical_key {
                    PhysicalKey::Code(KeyCode::ArrowLeft) => false,
                    PhysicalKey::Code(KeyCode::ArrowRight) => true,
                    _ => return false,
                }
            }
            WindowEvent::MouseInput {
                button,
                state: ElementState::Pressed,
                ..
            } => match button {
                MouseButton::Back => false,
                MouseButton::Forward => true,
                _ => return false,
            },
            _ => return false,
        };
        if !c.window.global::<crate::Theme>().get_history_nav()
            || c.window.get_covered()
            || panes::visiting(c)
            || !c.focused_window()
        {
            return false;
        }
        // No reconstruir modelos durante el despacho de winit.
        let weak = Rc::downgrade(c);
        let side = panes::side(c);
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(c) = weak.upgrade()
                && panes::side(&c) == side
                && !c.window.get_covered()
                && c.focused_window()
            {
                Self::go(&c, forward);
            }
        });
        true
    }

    fn go(c: &Controller, forward: bool) {
        let mut state = c.state.borrow_mut();
        if let Some(open) = state.open {
            state.history.visit(open);
        }
        let target = {
            let store = super::lock(&c.store);
            state.history.step(forward, |id| {
                panes::idle_side(c, id).is_none() && super::channel_selection(&store, id).is_some()
            })
        };
        drop(state);
        if let Some(id) = target {
            menu::go_to(c, id);
        }
    }
}

fn announceable(incoming: &[u64; 8], id: &str, mine: bool, pending: bool) -> bool {
    !mine
        && !pending
        && id
            .parse::<u64>()
            .is_ok_and(|id| id != 0 && incoming.contains(&id))
}

// Una región cortés por ventana. No lee contenido, nombres ni spoilers.
pub(super) fn announce(c: &Controller, incoming: &[u64; 8], rows: &[RowData]) {
    if c.announcement.running()
        || panes::visiting(c)
        || c.window.get_covered()
        || !c.window.global::<crate::Theme>().get_announce_messages()
        || !c.focused_window()
    {
        return;
    }
    if !rows
        .iter()
        .rev()
        .any(|r| announceable(incoming, &r.id, r.mine, r.pending))
    {
        return;
    }
    c.window
        .set_announcement(t!("Hay mensajes nuevos en este canal.").into());
    let weak = c.window.as_weak();
    c.announcement
        .start(TimerMode::SingleShot, Duration::from_secs(5), move || {
            if let Some(w) = weak.upgrade() {
                w.set_announcement(Default::default());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_live_messages_from_others_are_announced() {
        let batch = [23, 22, 0, 0, 0, 0, 0, 0];
        assert!(announceable(&batch, "22", false, false));
        assert!(!announceable(&batch, "22", true, false));
        assert!(!announceable(&batch, "23", false, true));
        assert!(!announceable(&batch, "21", false, false));
        assert!(!announceable(&batch, "0", false, false));
    }

    #[test]
    fn bounded_unique_and_branching() {
        let mut h = History::default();
        for id in 1..=60 {
            h.visit(id);
        }
        assert_eq!(h.ids.len(), LIMIT);
        assert_eq!(h.ids[0], 11);
        assert_eq!(h.step(false, |_| true), Some(59));
        h.visit(59);
        assert_eq!(h.step(true, |_| true), Some(60));
        assert_eq!(h.step(false, |_| true), Some(59));
        h.visit(15);
        assert_eq!(h.step(true, |_| true), None);
        assert_eq!(h.ids.iter().filter(|&&id| id == 15).count(), 1);
        assert_eq!(h.step(false, |_| true), Some(59));
    }

    #[test]
    fn denied_deleted_and_other_pane_are_skipped_both_ways() {
        let mut h = History::default();
        for id in 1..=5 {
            h.visit(id);
        }
        assert_eq!(h.step(false, |id| id <= 2), Some(2));
        assert_eq!(h.step(false, |_| false), None);
        assert_eq!(h.step(true, |_| false), None);
        assert_eq!(h.ids[h.cursor], 2);
        assert_eq!(h.step(true, |id| id == 4), Some(4));
    }
}
