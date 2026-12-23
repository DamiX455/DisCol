//! Hasta tres chats. Solo el activo ocupa el estado principal.
//! Las otras columnas conservan sus modelos por índice, sin copiar filas.

use std::mem::swap as exchange;

use super::*;
use crate::{PaneView, Panes};

/// Lo que tardan en soltarse las filas del chat cerrado.
const SETTLE: Duration = Duration::from_millis(400);

const PICK_ONE: &str = "Elige un canal de la lista.";

/// El lado que no es el activo.
#[derive(Default)]
struct Parked {
    /// Solo los campos de una conversación (ver [`swap`]).
    state: State,
    messages: Rc<VecModel<MessageItem>>,
    chips: Rc<VecModel<FileChip>>,
    typing_timer: Timer,
}

#[derive(Default)]
pub(super) struct Sides {
    parked: RefCell<[Option<Box<Parked>>; 3]>,
    floating: RefCell<Option<crate::ChatFloat>>,
    /// Índice de la columna cuyo estado se está usando, de 0 a 2.
    side: Cell<usize>,
    /// Poniendo al día el lado que no es el activo.
    visiting: Cell<bool>,
    /// Lado que tapa el foro abierto.
    page: Cell<usize>,
}

fn ui(c: &Controller) -> Panes<'_> {
    c.window.global::<Panes>()
}

fn count(c: &Controller) -> usize {
    1 + c.panes.parked.borrow().iter().flatten().count()
}

pub(super) fn split(c: &Controller) -> bool {
    count(c) > 1
}

pub(super) fn channels(c: &Controller) -> [Option<u64>; 3] {
    let mut ids = c
        .panes
        .parked
        .borrow()
        .each_ref()
        .map(|p| p.as_ref().and_then(|p| p.state.open));
    ids[side(c)] = c.state.borrow().open;
    ids
}

pub(super) fn idle_side(c: &Controller, ch: u64) -> Option<usize> {
    c.panes
        .parked
        .borrow()
        .iter()
        .position(|p| p.as_ref().is_some_and(|p| p.state.open == Some(ch)))
}

/// Lado que describe el estado (para lo que se guarda por lado).
pub(super) fn side(c: &Controller) -> usize {
    c.panes.side.get()
}

/// Se está poniendo al día el otro lado: lo que es solo del activo (la
/// búsqueda en el canal, la barra del hilo) no se toca.
pub(super) fn visiting(c: &Controller) -> bool {
    c.panes.visiting.get()
}

/// Lo primero que dé `f` en las filas de los dos lados (antes el activo).
pub(super) fn any_row<T>(c: &Controller, f: &dyn Fn(&RowData) -> Option<T>) -> Option<T> {
    let here = c.state.borrow().data.iter().find_map(f);
    here.or_else(|| {
        let p = c.panes.parked.borrow();
        p.iter()
            .flatten()
            .find_map(|v| v.state.data.iter().find_map(f))
    })
}

/// Posición de un mensaje en el otro lado.
pub(super) fn idle_index(c: &Controller, id: &str) -> Option<i32> {
    let p = c.panes.parked.borrow();
    p.iter()
        .flatten()
        .find_map(|v| row_index(&v.state.data, id))
}

/// Las filas del otro lado, para soltar las imágenes que no se ven.
pub(super) fn with_idle_rows(c: &Controller, f: &mut dyn FnMut(&mut VecDeque<String>, &[RowData])) {
    for p in c.panes.parked.borrow_mut().iter_mut().flatten() {
        f(&mut p.state.shown, &p.state.data);
    }
}

// ------------------------------------------------------------ intercambio

fn parked_view(g: &Panes<'_>, i: usize) -> PaneView {
    match i {
        0 => g.get_parked_main(),
        1 => g.get_idle(),
        _ => g.get_parked_third(),
    }
}

fn park(g: &Panes<'_>, i: usize, v: PaneView) {
    match i {
        0 => g.set_parked_main(v),
        1 => g.set_idle(v),
        _ => g.set_parked_third(v),
    }
}

pub(super) fn draft(g: &Panes<'_>, i: usize) -> SharedString {
    match i {
        0 => g.get_draft_main(),
        1 => g.get_draft_side(),
        _ => g.get_draft_third(),
    }
}

pub(super) fn set_draft(g: &Panes<'_>, i: usize, v: SharedString) {
    match i {
        0 => g.set_draft_main(v),
        1 => g.set_draft_side(v),
        _ => g.set_draft_third(v),
    }
}

/// Cambia una conversación por la otra, en el estado y en la ventana.
fn swap(c: &Controller, to: usize) {
    let from = side(c);
    let mut parked = c.panes.parked.borrow_mut();
    let Some(mut p) = parked[to].take() else {
        return;
    };
    swap_state(&mut c.state.borrow_mut(), &mut p.state);
    exchange(&mut *c.messages.borrow_mut(), &mut p.messages);
    exchange(&mut *c.file_chips.borrow_mut(), &mut p.chips);
    exchange(&mut *c.typing_timer.borrow_mut(), &mut p.typing_timer);
    parked[from] = Some(p);
    drop(parked);
    let g = ui(c);
    let next = parked_view(&g, to);
    park(&g, from, view(&c.window));
    park(&g, to, PaneView::default());
    show(&c.window, next);
    c.panes.side.set(to);
}

/// Lo que es de cada conversación. El resto (envíos pendientes, imágenes
/// pedidas, sugerencias, ficha ampliada…) es de toda la ventana.
fn swap_state(a: &mut State, b: &mut State) {
    exchange(&mut a.selection, &mut b.selection);
    exchange(&mut a.open, &mut b.open);
    exchange(&mut a.history, &mut b.history);
    exchange(&mut a.rows, &mut b.rows);
    exchange(&mut a.aliases, &mut b.aliases);
    exchange(&mut a.typing_user, &mut b.typing_user);
    exchange(&mut a.auto_open, &mut b.auto_open);
    exchange(&mut a.auto_candidates, &mut b.auto_candidates);
    exchange(&mut a.data, &mut b.data);
    exchange(&mut a.shown, &mut b.shown);
    exchange(&mut a.mentions, &mut b.mentions);
    exchange(&mut a.unread_mark, &mut b.unread_mark);
}

/// Lo que enseña el lado activo.
fn view(w: &AppWindow) -> PaneView {
    PaneView {
        messages: w.get_messages(),
        older_epoch: w.get_older_epoch(),
        history_start: w.get_history_start(),
        has_newer: w.get_has_newer(),
        unread_index: w.get_unread_index(),
        title: w.get_channel_title(),
        dm: w.get_dm_open(),
        group: w.get_group_open(),
        thread: w.get_thread_open(),
        locked: w.get_composer_locked(),
        typing: w.get_typing_text(),
        empty: w.get_empty_text(),
        channel: w.get_composer_channel(),
        reply_id: w.get_reply_id(),
        reply_author: w.get_reply_author(),
        editing_id: w.get_editing_id(),
        files: w.get_files(),
        upload: w.get_upload_status(),
    }
}

fn show(w: &AppWindow, v: PaneView) {
    w.set_messages(v.messages);
    w.set_older_epoch(v.older_epoch);
    w.set_history_start(v.history_start);
    w.set_has_newer(v.has_newer);
    w.set_unread_index(v.unread_index);
    w.set_channel_title(v.title);
    w.set_dm_open(v.dm);
    w.set_group_open(v.group);
    w.set_thread_open(v.thread);
    w.set_composer_locked(v.locked);
    w.set_typing_text(v.typing);
    w.set_empty_text(v.empty);
    w.set_composer_channel(v.channel);
    w.set_reply_id(v.reply_id);
    w.set_reply_author(v.reply_author);
    w.set_editing_id(v.editing_id);
    w.set_files(v.files);
    w.set_upload_status(v.upload);
}

fn visit(c: &Controller, to: usize, f: impl FnOnce()) {
    let original = side(c);
    c.panes.visiting.set(true);
    swap(c, to);
    f();
    swap(c, original);
    c.panes.visiting.set(false);
}

pub(super) fn in_idle(c: &Controller, mut f: impl FnMut()) {
    if visiting(c) {
        return;
    }
    for i in 0..count(c) {
        if i != side(c) {
            visit(c, i, &mut f);
        }
    }
}

pub(super) fn on_channel(c: &Controller, ch: u64, f: impl FnOnce()) -> bool {
    if c.state.borrow().open == Some(ch) {
        f();
        return true;
    }
    if !visiting(c)
        && let Some(i) = idle_side(c, ch)
    {
        visit(c, i, f);
        return true;
    }
    false
}

// ---------------------------------------------------------- lado activo

pub(super) fn hide_float(c: &Controller) {
    ui(c).set_floating(false);
    let window = c.panes.floating.borrow_mut().take();
    if let Some(w) = window {
        let _ = w.hide();
    }
}

pub(super) fn float_focused(c: &Controller) -> bool {
    c.panes
        .floating
        .borrow()
        .as_ref()
        .is_some_and(|w| crate::system::is_foreground(crate::system::native_hwnd(w.window())))
}

fn sync_float(c: &Controller) {
    if visiting(c) {
        return;
    }
    let v = c.window.get_current();
    if v.channel.is_empty() || extras::streamer_on(c) || crate::guard::hidden() {
        hide_float(c);
        return;
    }
    if let Some(w) = c.panes.floating.borrow().as_ref() {
        if w.get_view() != v {
            w.set_view(v);
        }
        let draft = c.draft();
        if w.get_draft() != draft {
            w.set_draft(draft);
        }
    }
}

// Otra vista del modelo activo. La identidad del canal se valida también
// entre un cambio de panel y la siguiente actualización de Slint.
fn float(c: &Controller) {
    if c.panes.floating.borrow().is_some()
        || c.window.get_composer_channel().is_empty()
        || extras::streamer_on(c)
        || crate::guard::hidden()
    {
        return;
    }
    let Ok(w) = crate::ChatFloat::new() else {
        c.show_error(t!("No se pudo abrir el chat flotante."));
        return;
    };
    crate::plugins::inherit(&c.window, &w.global::<crate::Theme>());
    w.set_max_chars(c.window.get_max_message_chars());
    w.set_view(c.window.get_current());
    w.set_draft(c.draft());
    let generation = c.generation;
    let live = move || current().filter(|c| c.generation == generation);
    w.on_edited(move |channel, text| {
        if let Some(c) = live().filter(|c| c.window.get_composer_channel() == channel) {
            c.set_draft(text);
        }
    });
    w.on_act(move |channel, what, id, data| {
        if let Some(c) = live().filter(|c| c.window.get_composer_channel() == channel) {
            let typing = what == "typing";
            c.window
                .invoke_pane_act(ui(&c).get_active(), what, id, data);
            // El editor notifica que se está escribiendo antes de enviar el nuevo texto.
            if !typing {
                sync_float(&c);
            }
        }
    });
    w.on_load(move |older| {
        if let Some(c) = live() {
            if older {
                c.window.invoke_load_older()
            } else {
                c.window.invoke_load_newer()
            }
        }
    });
    w.on_shown(move |id| {
        if let Some(c) = live() {
            c.window.invoke_message_shown(id)
        }
    });
    w.on_index_of(move |id| live().map_or(-1, |c| c.window.invoke_message_index(id)));
    w.on_copy_text_of(move |what, id| {
        live()
            .map(|c| c.window.invoke_message_copy(what, id))
            .unwrap_or_default()
    });
    w.on_paste(move || live().is_some_and(|c| c.window.invoke_paste_files()));
    w.window().on_close_requested(move || {
        if let Some(c) = live() {
            hide_float(&c);
        }
        slint::CloseRequestResponse::HideWindow
    });
    if w.show().is_err() {
        c.show_error(t!("No se pudo mostrar el chat flotante."));
        return;
    }
    *c.panes.floating.borrow_mut() = Some(w);
    ui(c).set_floating(true);
}

pub(super) fn connect(c: &Rc<Controller>) {
    let g = ui(c);
    let generation = c.generation;
    let live = move || current().filter(|c| c.generation == generation);
    g.set_enhanced(crate::prefs::read("navegacion.ini").as_deref() != Some("0"));
    g.on_toggle_enhanced(move || {
        if let Some(c) = live() {
            let g = ui(&c);
            let enabled = !g.get_enhanced();
            g.set_enhanced(enabled);
            crate::prefs::save("navegacion.ini", if enabled { "1" } else { "0" });
            if !enabled {
                hide_float(&c);
            }
            c.refresh_channels();
            c.refresh_voice();
        }
    });
    g.on_sync_float(move || {
        if let Some(c) = live() {
            sync_float(&c)
        }
    });
    g.on_float_chat(move || {
        if let Some(c) = live() {
            if ui(&c).get_floating() {
                hide_float(&c)
            } else {
                float(&c)
            }
        }
    });
    g.on_activate(move |side| {
        if let (Some(c), Ok(side)) = (live(), usize::try_from(side)) {
            activate(&c, side);
        }
    });
    g.on_open_aside(move |id| {
        if let (Some(c), Ok(ch)) = (live(), id.parse()) {
            open_aside(&c, ch);
        }
    });
    g.on_flip(move || {
        if let Some(c) = live() {
            let g = ui(&c);
            g.set_flipped(!g.get_flipped());
            remember(&c);
        }
    });
    g.on_close(move |side| {
        // Tras el clic: el botón pulsado se va con su lado.
        Timer::single_shot(Duration::ZERO, move || {
            if let (Some(c), Ok(side)) = (live(), usize::try_from(side)) {
                close(&c, side);
            }
        });
    });
    g.on_load(move |which, older| {
        let Some(c) = live() else { return };
        // Solo hace falta su canal: no se activa ni se intercambia nada.
        let open = usize::try_from(which)
            .ok()
            .and_then(|i| channels(&c).get(i).copied().flatten());
        if let Some(ch) = open {
            c.command(if older {
                UiCommand::LoadOlder(ch)
            } else {
                UiCommand::LoadNewer(ch)
            });
        }
    });
}

/// Botón del ratón en (x, y) de la ventana, antes de que Slint lo reparta:
/// lo pulsado ya es del lado activo.
pub(super) fn pressed(c: &Controller, x: f32, y: f32) {
    if !split(c) {
        return;
    }
    if let Ok(side) = usize::try_from(c.window.invoke_pane_at(x, y)) {
        activate(c, side);
    }
}

/// El lado `to` pasa a ser el activo: el teclado, los atajos, la cabecera
/// y las listas de canales y miembros van con él.
pub(super) fn activate(c: &Controller, to: usize) {
    if visiting(c) || !split(c) || to >= count(c) || to == side(c) {
        return;
    }
    switch(c, to);
    c.window.invoke_focus_composer();
    let open = c.state.borrow().open;
    if let Some(ch) = open {
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(c) = current() {
                c.maybe_ack(ch);
            }
        });
    }
}

/// [`activate`] sin mover el foco ni dar nada por leído.
fn switch(c: &Controller, target: usize) {
    c.close_picker();
    c.clear_suggestions();
    menu::conversation_changed(c);
    editor::switched(c);
    settle_selection(c);
    let (from, old) = {
        let st = c.state.borrow();
        (st.open, st.selection)
    };
    swap(c, target);
    ui(c).set_active(target as i32);
    let (to, now) = {
        let st = c.state.borrow();
        (st.open, st.selection)
    };
    c.attach.borrow_mut().moved(from, to);
    c.refresh_files();
    if let Some(sel) = now.filter(|_| now != old) {
        c.select_context(sel);
    }
    c.refresh_channels();
    members::context_changed(c);
    threads::pane_changed(c);
    search::conversation_changed(c);
    voice_notes::pane_changed(c, to);
    selector::refresh_quick(c);
}

/// La lista de la izquierda pudo quedarse en otro servidor sin abrir nada
/// allí: cada lado recuerda el de su conversación.
fn settle_selection(c: &Controller) {
    let open = c.state.borrow().open;
    let Some(open) = open else { return };
    let sel = channel_selection(&lock(&c.store), open);
    if sel.is_some() {
        c.state.borrow_mut().selection = sel;
    }
}

// ---------------------------------------------------------- abrir y cerrar

/// Se puede abrir al lado: un canal con mensajes que no está ya a la vista.
pub(super) fn can_open_aside(c: &Controller, ch: u64) -> bool {
    c.can_open(ch) && c.state.borrow().open != Some(ch) && idle_side(c, ch).is_none()
}

/// Añade una columna hasta el límite y después reutiliza la siguiente.
pub(super) fn open_aside(c: &Controller, ch: u64) {
    if let Some(i) = idle_side(c, ch) {
        activate(c, i);
        return;
    }
    let open = c.state.borrow().open;
    if open == Some(ch) {
        return;
    }
    if !c.can_open(ch) {
        // Un foro: en este lado, como un clic normal.
        forum::open(c, ch);
        return;
    }
    if open.is_none() && forum::shown().is_none() {
        menu::go_to(c, ch);
        return;
    }
    let n = count(c);
    let limit = if ui(c).get_enhanced() { 3 } else { 2 };
    let target = if n < limit {
        let p = Box::<Parked>::default();
        let g = ui(c);
        park(
            &g,
            n,
            PaneView {
                messages: ModelRc::from(Rc::clone(&p.messages)),
                files: ModelRc::from(Rc::clone(&p.chips)),
                unread_index: -1,
                ..Default::default()
            },
        );
        set_draft(&g, n, SharedString::new());
        c.panes.parked.borrow_mut()[n] = Some(p);
        g.set_split(true);
        g.set_triple(n == 2);
        n
    } else {
        (side(c) + 1) % n
    };
    switch(c, target);
    menu::go_to(c, ch);
    c.window.invoke_focus_composer();
}

/// Al cerrar se desplazan las columnas siguientes con sus borradores.
pub(super) fn close(c: &Controller, which: usize) {
    let n = count(c);
    if visiting(c) || n < 2 || which >= n {
        return;
    }
    if which == side(c) {
        switch(c, if which == 0 { 1 } else { 0 });
    }
    let g = ui(c);
    let forum_here = forum::shown().is_some() && c.panes.page.get() == which;
    let gone = c.panes.parked.borrow_mut()[which].take();
    let closed = gone.as_ref().and_then(|p| p.state.open);
    if let Some(ch) = closed {
        c.keep_draft(ch, &draft(&g, which));
        c.stop_clip_of(&|id| {
            gone.as_ref()
                .is_some_and(|p| row_index(&p.state.data, id).is_some())
        });
    }
    drop(gone);
    c.panes.parked.borrow_mut()[which..n].rotate_left(1);
    for i in which..n - 1 {
        park(&g, i, parked_view(&g, i + 1));
        set_draft(&g, i, draft(&g, i + 1));
    }
    park(&g, n - 1, PaneView::default());
    set_draft(&g, n - 1, SharedString::new());
    let shifted = |i: usize| i - usize::from(i > which);
    c.panes.side.set(shifted(side(c)));
    c.panes.page.set(if forum_here {
        0
    } else {
        shifted(c.panes.page.get())
    });
    g.set_active(side(c) as i32);
    g.set_page_side(c.panes.page.get() as i32);
    g.set_triple(false);
    g.set_split(n == 3);
    if n == 2 {
        g.set_flipped(false);
    }
    if forum_here {
        forum::left(c);
    }
    if let Some(ch) = closed {
        lock(&c.store).close_channel(ch);
    }
    if n == 3 {
        changed(c)
    } else {
        lock(&c.store).set_viewed([None; 3]);
        sidebar::set_pair(None);
    }
    threads::leave(c);
    c.release_emptied();
    c.refresh_channels();
    c.refresh_files();
    image_rest::arm(c);
    c.window.invoke_focus_composer();
    Timer::single_shot(SETTLE, crate::system::compact_heap);
}

pub(super) fn enforce_idle(c: &Controller) {
    if visiting(c) {
        return;
    }
    for (i, ch) in channels(c).into_iter().enumerate().rev() {
        if i != side(c)
            && let Some(ch) = ch
            && !c.can_open(ch)
        {
            close(c, i);
            c.drafts.borrow_mut().retain(|d| d.0 != ch);
        }
    }
}

pub(super) fn changed(c: &Controller) {
    if split(c) {
        lock(&c.store).set_viewed(channels(c));
        remember(c);
    }
}

pub(super) fn page_opened(c: &Controller) {
    if !page_here(c) {
        in_idle(c, || {
            if c.state.borrow().open.is_none() {
                c.window.set_empty_text(t!(PICK_ONE).into())
            }
        });
    }
    c.panes.page.set(side(c));
    ui(c).set_page_side(side(c) as i32);
}

/// El foro abierto es del lado activo (o hay un solo chat).
pub(super) fn page_here(c: &Controller) -> bool {
    !split(c) || c.panes.page.get() == side(c)
}

// ------------------------------------------------------------- recordarlos

fn remember(c: &Controller) {
    let [Some(main), Some(second), _] = channels(c) else {
        return;
    };
    sidebar::set_pair(Some(sidebar::Pair {
        main,
        second,
        flipped: ui(c).get_flipped(),
    }));
}

/// Al arrancar: los dos chats de la última vez. `false`: no había, o ya no
/// se puede abrir ninguno.
pub(super) fn restore(c: &Controller) -> bool {
    let Some(pair) = sidebar::pair() else {
        return false;
    };
    let found: Vec<u64> = [pair.main, pair.second]
        .into_iter()
        .filter(|&ch| c.can_open(ch))
        .collect();
    match found[..] {
        [main, second] => {
            menu::go_to(c, main);
            open_aside(c, second);
            ui(c).set_flipped(pair.flipped);
            remember(c);
            activate(c, 0);
            true
        }
        [only] => {
            sidebar::set_pair(None);
            menu::go_to(c, only);
            true
        }
        _ => {
            sidebar::set_pair(None);
            false
        }
    }
}

/// app_mock: los dos chats y las barras, sin ratón ni teclado.
#[cfg(feature = "mock")]
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub enum PaneScript {
    Aside(u64),
    Activate(usize),
    Flip,
    Close(usize),
    /// El ratón en (x, y): barras que se esconden solas.
    Pointer(f32, f32),
    /// Pulsar en (x, y): activa el lado de debajo, como un clic de verdad.
    Press(f32, f32),
    AutoHide,
    /// Anchos de canales y miembros.
    Widths(f32, f32),
    Size(f32, f32),
    /// Como si los dos chats fueran los de la última vez (antes de READY).
    Remembered(u64, u64),
}

#[cfg(feature = "mock")]
#[allow(dead_code)]
pub fn pane_script(action: PaneScript) {
    let Some(c) = current() else { return };
    let s = c.window.global::<crate::Sidebar>();
    match action {
        PaneScript::Aside(ch) => open_aside(&c, ch),
        PaneScript::Activate(side) => activate(&c, side),
        PaneScript::Flip => ui(&c).invoke_flip(),
        PaneScript::Close(side) => close(&c, side),
        PaneScript::Pointer(x, y) => sidebar::pointer(&c, Some((x, y))),
        PaneScript::Press(x, y) => pressed(&c, x, y),
        PaneScript::AutoHide => {
            s.invoke_set_auto("left".into(), true);
            s.invoke_set_auto("right".into(), true);
        }
        PaneScript::Widths(channels, members) => {
            s.set_channels_width(channels);
            s.set_members_width(members);
            s.invoke_resized();
        }
        PaneScript::Remembered(main, second) => sidebar::set_pair(Some(sidebar::Pair {
            main,
            second,
            flipped: true,
        })),
        PaneScript::Size(w, h) => c.window.window().set_size(slint::LogicalSize::new(w, h)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation(ch: u64) -> State {
        State {
            selection: Some(Selection::Guild(ch * 10)),
            open: Some(ch),
            rows: vec![(ch.to_string(), ch)],
            unread_mark: Some(ch + 1),
            next_seq: ch,
            ..State::default()
        }
    }

    /// Cada lado se lleva lo suyo; lo de toda la ventana no se mueve.
    #[test]
    fn sides_swap_only_their_conversation() {
        let (mut a, mut b) = (conversation(1), conversation(2));
        a.history.visit(7);
        a.history.visit(1);
        b.history.visit(8);
        b.history.visit(2);
        a.shown.push_back("9".into());
        swap_state(&mut a, &mut b);
        assert_eq!((a.open, b.open), (Some(2), Some(1)));
        assert_eq!(a.history.step(false, |_| true), Some(8));
        assert_eq!(b.history.step(false, |_| true), Some(7));
        assert_eq!(a.selection, Some(Selection::Guild(20)));
        assert_eq!(a.rows, [("2".to_owned(), 2)]);
        assert_eq!((a.unread_mark, b.unread_mark), (Some(3), Some(2)));
        assert!(a.shown.is_empty() && b.shown.len() == 1);
        assert_eq!(a.next_seq, 1, "el contador de envíos es común");
    }

    /// Los archivos elegidos esperan con su conversación, no se pierden.
    #[test]
    fn chosen_files_follow_their_side() {
        let file = |name: &str| Picked {
            path: name.into(),
            name: name.into(),
            size: 10,
            thumb: None,
        };
        let mut a = Attach::default();
        a.add(vec![file("uno.txt")]).unwrap();
        a.moved(Some(1), Some(2));
        assert!(a.chips().is_empty());
        assert_eq!(a.parked_chips(Some(1)).len(), 1);
        a.add(vec![file("dos.txt"), file("tres.txt")]).unwrap();
        a.moved(Some(2), Some(1));
        assert_eq!(a.chips()[0].name, "uno.txt");
        assert_eq!(a.parked_chips(Some(2)).len(), 2);
        assert!(a.parked_chips(None).is_empty());
    }

    fn view_of(title: &str) -> PaneView {
        let rows = vec![MessageItem {
            id: title.into(),
            author: "Ana".into(),
            group_start: true,
            ..Default::default()
        }];
        PaneView {
            messages: ModelRc::new(VecModel::from(rows)),
            title: title.into(),
            channel: title.into(),
            unread_index: -1,
            ..Default::default()
        }
    }

    #[test]
    fn float_observes_changes_in_the_original_model() {
        i_slint_backend_testing::init_no_event_loop();
        let w = crate::ChatFloat::new().unwrap();
        let rows = Rc::new(VecModel::<MessageItem>::default());
        w.set_view(PaneView {
            messages: ModelRc::from(Rc::clone(&rows)),
            ..Default::default()
        });
        rows.push(MessageItem {
            id: "42".into(),
            ..Default::default()
        });
        assert_eq!(w.get_view().messages.row_data(0).unwrap().id, "42");
        rows.remove(0);
        assert_eq!(w.get_view().messages.row_count(), 0);
    }

    /// La ventana cambia de lado y vuelve sin perder nada, con su borrador,
    /// y por debajo de 900 px solo se ve el activo.
    #[test]
    fn the_window_shows_each_side_in_its_place() {
        i_slint_backend_testing::init_no_event_loop();
        // Canales 72 + 240: pegada, el chat empieza a la derecha de 312; la
        // que flota deja además 10 px a cada lado, que no son de ningún chat.
        for (floating, chat) in [(false, 312.), (true, 332.)] {
            each_side_in_its_place(floating, chat);
        }
    }

    fn each_side_in_its_place(floating: bool, chat: f32) {
        let w = AppWindow::new().unwrap();
        w.global::<crate::Sidebar>().set_floating(floating);
        w.window().set_size(slint::LogicalSize::new(1100., 700.));
        let g = w.global::<Panes>();
        show(&w, view_of("uno"));
        g.set_idle(view_of("dos"));
        g.set_split(true);
        g.set_draft_main("borrador uno".into());
        g.set_draft_side("borrador dos".into());
        w.show().unwrap();
        let tick = || i_slint_backend_testing::testing_backend::mock_elapsed_time(300);
        tick();
        assert!(w.get_dual());
        assert_eq!(w.invoke_pane_at(chat + 4., 300.), 0);
        assert_eq!(w.invoke_pane_at(chat - 4., 300.), -1);
        assert_eq!(w.invoke_pane_at(1080., 300.), 1);
        assert_eq!(w.invoke_pane_at(100., 300.), -1);
        assert_eq!(w.invoke_pane_at(1080., 20.), -1, "la cabecera es común");
        g.set_flipped(true);
        assert_eq!(w.invoke_pane_at(chat + 4., 300.), 1);
        g.set_flipped(false);

        let (old, idle) = (view(&w), g.get_idle());
        assert!(old == view_of_same(&w) && old != idle);
        g.set_parked_main(old.clone());
        g.set_idle(PaneView::default());
        show(&w, idle.clone());
        g.set_active(1);
        tick();
        assert_eq!(w.get_channel_title(), "dos");
        assert_eq!(g.get_draft_main(), "borrador uno");
        assert_eq!(g.get_draft_side(), "borrador dos");
        assert!(view(&w) == idle && g.get_parked_main() == old);

        w.window().set_size(slint::LogicalSize::new(1500., 700.));
        g.set_triple(true);
        g.set_parked_third(view_of("tres"));
        set_draft(&g, 2, "borrador tres".into());
        tick();
        assert_eq!(w.invoke_pane_at(1470., 300.), 2);
        assert_eq!(draft(&g, 2), "borrador tres");
        assert_eq!(draft(&g, 1), "borrador dos");
        g.set_third_share(0.45);
        tick();
        assert_eq!(w.invoke_pane_at(1030., 300.), 2);
        assert_eq!(w.invoke_pane_at(350., 300.), 0);

        w.window().set_size(slint::LogicalSize::new(760., 700.));
        tick();
        assert!(!w.get_dual());
        assert_eq!(w.invoke_pane_at(400., 300.), 1, "solo el activo");
    }

    fn view_of_same(w: &AppWindow) -> PaneView {
        view(w)
    }
}
