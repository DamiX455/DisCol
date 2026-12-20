//! Pictures of messages that are off screen give their pixels back once
//! the list rests: a photo in its 400×300 box takes 360 KB, and the cache
//! used to keep those of three channels. The rows on screen are never
//! touched. Scrolling back asks for the picture again, like the first time,
//! and the loader decodes it from the downloaded file it still has
//! (`images::FILES_BYTES`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, Timer, TimerMode};

use super::{Controller, RowData, current, panes};
use crate::bridge::ImageKey;

/// Nothing new on screen for this long.
const REST: Duration = Duration::from_secs(10);
/// The rows answer in the next turn of the event loop.
const ANSWER: Duration = Duration::from_millis(50);
/// From letting the pictures go to giving the free heap back.
const SETTLE: Duration = Duration::from_secs(1);

thread_local! {
    static TIMER: Timer = Timer::default();
    /// Ids of the rows that answered.
    static ON_SCREEN: RefCell<HashSet<String>> = RefCell::default();
    /// Counts [`arm`]: a row that appears while asking cancels the round.
    static ROUND: Cell<u64> = const { Cell::new(0) };
}

pub(super) fn connect(c: &Rc<Controller>) {
    c.window.global::<crate::RowProbe>().on_on_screen(|id| {
        ON_SCREEN.with_borrow_mut(|s| s.insert(id.into()));
    });
}

/// Something new came on screen: the wait starts again.
pub(super) fn arm(c: &Controller) {
    ROUND.set(ROUND.get() + 1);
    let generation = c.generation;
    TIMER.with(|t| {
        t.start(TimerMode::SingleShot, REST, move || {
            if let Some(c) = current().filter(|c| c.generation == generation) {
                ask(&c);
            }
        });
    });
}

fn ask(c: &Controller) {
    // «Desactivar optimización en segundo plano» (plugins).
    if !c.visible.get() || crate::plugins::no_trim() {
        return;
    }
    ON_SCREEN.with_borrow_mut(HashSet::clear);
    let probe = c.window.global::<crate::RowProbe>();
    probe.set_tick(probe.get_tick().wrapping_add(1));
    let (generation, round) = (c.generation, ROUND.get());
    Timer::single_shot(ANSWER, move || {
        if let Some(c) = current().filter(|c| c.generation == generation)
            && can_release(c.visible.get(), round, crate::plugins::no_trim())
        {
            release(&c);
        }
    });
}

fn release(c: &Controller) {
    let on_screen = ON_SCREEN.take();
    let gone = {
        let mut st = c.state.borrow_mut();
        // Only these are asked again for pictures still missing.
        st.shown.retain(|id| on_screen.contains(id));
        let seen = |rows: &[RowData]| -> Vec<ImageKey> {
            rows.iter()
                .filter(|r| on_screen.contains(&r.id))
                .flat_map(|r| r.images())
                .map(|req| req.key.clone())
                .collect()
        };
        let mut keys = seen(&st.data);
        panes::with_idle_rows(c, &mut |shown, data| {
            shown.retain(|id| on_screen.contains(id));
            keys.extend(seen(data));
        });
        let keep: HashSet<&ImageKey> = keys.iter().collect();
        c.images.borrow_mut().keep_only(&keep)
    };
    if gone {
        // Only the rows that lost a picture are rebuilt, all off screen.
        c.refresh_messages();
        // Slint drops the old rows in its next turn.
        Timer::single_shot(SETTLE, crate::system::compact_heap);
    }
}

fn can_release(visible: bool, round: u64, no_trim: bool) -> bool {
    visible && !no_trim && ROUND.get() == round
}

#[test]
fn astra2_opt_out_while_rows_answer() {
    let round = ROUND.get();
    assert!(can_release(true, round, false));
    assert!(!can_release(true, round, true));
    assert!(!can_release(false, round, false));
    assert!(!can_release(true, round.wrapping_add(1), false));
}
