//! Dos chats en paralelo.
//!
//! El estado de la ventana y `Controller::state` son siempre los del lado
//! activo: todo lo demás de la interfaz trabaja como con un solo chat. El
//! otro lado espera entero en [`Parked`] y se intercambia con [`swap`] al
//! cambiar de lado, o un momento para ponerlo al día ([`in_idle`]). Con un
//! solo chat `Parked` no existe, y al cerrar el segundo se suelta con sus
//! mensajes y sus imágenes.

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
    parked: RefCell<Option<Box<Parked>>>,
    /// Lado que describe ahora el estado: 0 el principal, 1 el segundo.
    side: Cell<usize>,
    /// Poniendo al día el lado que no es el activo.
    visiting: Cell<bool>,
    /// Lado que tapa el foro abierto.
    page: Cell<usize>,
}

fn ui(c: &Controller) -> Panes<'_> {
    c.window.global::<Panes>()
}

/// Hay dos chats.
pub(super) fn split(c: &Controller) -> bool {
    c.panes.parked.borrow().is_some()
}

/// Conversación del lado que no es el activo.
pub(super) fn idle_open(c: &Controller) -> Option<u64> {
    c.panes.parked.borrow().as_ref()?.state.open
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
        p.as_ref()?.state.data.iter().find_map(f)
    })
}

/// Posición de un mensaje en el otro lado.
pub(super) fn idle_index(c: &Controller, id: &str) -> Option<i32> {
    let p = c.panes.parked.borrow();
    row_index(&p.as_ref()?.state.data, id)
}

/// Las filas del otro lado, para soltar las imágenes que no se ven.
pub(super) fn with_idle_rows(c: &Controller, f: &mut dyn FnMut(&mut VecDeque<String>, &[RowData])) {
    if let Some(p) = c.panes.parked.borrow_mut().as_mut() {
        f(&mut p.state.shown, &p.state.data);
    }
}

// ------------------------------------------------------------ intercambio

/// Cambia una conversación por la otra, en el estado y en la ventana.
fn swap(c: &Controller) {
    let mut parked = c.panes.parked.borrow_mut();
    let Some(p) = parked.as_mut() else { return };
    swap_state(&mut c.state.borrow_mut(), &mut p.state);
    exchange(&mut *c.messages.borrow_mut(), &mut p.messages);
    exchange(&mut *c.file_chips.borrow_mut(), &mut p.chips);
    exchange(&mut *c.typing_timer.borrow_mut(), &mut p.typing_timer);
    drop(parked);
    let next = ui(c).get_idle();
    ui(c).set_idle(view(&c.window));
    show(&c.window, next);
    c.panes.side.set(1 - c.panes.side.get());
}

/// Lo que es de cada conversación. El resto (envíos pendientes, imágenes
/// pedidas, sugerencias, ficha ampliada…) es de toda la ventana.
fn swap_state(a: &mut State, b: &mut State) {
    exchange(&mut a.selection, &mut b.selection);
    exchange(&mut a.open, &mut b.open);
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

/// `f` sobre el otro lado, sin activarlo. Con un solo chat no hace nada.
/// No se llama con el estado prestado.
pub(super) fn in_idle(c: &Controller, f: impl FnOnce()) {
    if visiting(c) || !split(c) {
        return;
    }
    c.panes.visiting.set(true);
    swap(c);
    f();
    swap(c);
    c.panes.visiting.set(false);
}

/// `f` sobre el lado que tenga abierto `ch`, si hay alguno.
pub(super) fn on_channel(c: &Controller, ch: u64, f: impl FnOnce()) -> bool {
    if c.state.borrow().open == Some(ch) {
        f();
        return true;
    }
    if visiting(c) || idle_open(c) != Some(ch) {
        return false;
    }
    in_idle(c, f);
    true
}

// ---------------------------------------------------------- lado activo

pub(super) fn connect(c: &Rc<Controller>) {
    let g = ui(c);
    let generation = c.generation;
    let live = move || current().filter(|c| c.generation == generation);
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
        let open = if usize::try_from(which) == Ok(side(&c)) {
            c.state.borrow().open
        } else {
            idle_open(&c)
        };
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
    if visiting(c) || !split(c) || to > 1 || to == side(c) {
        return;
    }
    switch(c);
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
fn switch(c: &Controller) {
    c.close_picker();
    c.clear_suggestions();
    menu::conversation_changed(c);
    editor::switched(c);
    settle_selection(c);
    let (from, old) = {
        let st = c.state.borrow();
        (st.open, st.selection)
    };
    swap(c);
    ui(c).set_active(i32::from(side(c) == 1));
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
    c.can_open(ch) && c.state.borrow().open != Some(ch) && idle_open(c) != Some(ch)
}

/// «Abrir al lado»: en el otro lado, que se crea si no existe.
pub(super) fn open_aside(c: &Controller, ch: u64) {
    if idle_open(c) == Some(ch) {
        activate(c, 1 - side(c));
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
    if !split(c) {
        let p = Box::<Parked>::default();
        let g = ui(c);
        g.set_idle(PaneView {
            messages: ModelRc::from(Rc::clone(&p.messages)),
            files: ModelRc::from(Rc::clone(&p.chips)),
            unread_index: -1,
            ..Default::default()
        });
        g.set_draft_side(SharedString::new());
        *c.panes.parked.borrow_mut() = Some(p);
        g.set_split(true);
    }
    switch(c);
    menu::go_to(c, ch);
    c.window.invoke_focus_composer();
}

/// Cierra un lado. El que queda es el principal y el activo.
pub(super) fn close(c: &Controller, which: usize) {
    if visiting(c) || !split(c) || which > 1 {
        return;
    }
    if which == side(c) {
        switch(c);
    }
    let g = ui(c);
    let forum_here = forum::shown().is_some() && c.panes.page.get() == which;
    let closed = idle_open(c);
    if let Some(ch) = closed {
        // Su borrador se queda para cuando se vuelva a abrir.
        let text = if which == 0 {
            g.get_draft_main()
        } else {
            g.get_draft_side()
        };
        c.keep_draft(ch, &text);
        c.stop_clip_of(&|id| idle_index(c, id).is_some());
    }
    let draft = c.draft();
    let gone = c.panes.parked.borrow_mut().take();
    drop(gone);
    c.panes.side.set(0);
    c.panes.page.set(0);
    g.set_draft_main(draft);
    g.set_draft_side(SharedString::new());
    g.set_active(0);
    g.set_page_side(0);
    g.set_split(false);
    g.set_flipped(false);
    g.set_idle(PaneView::default());
    if forum_here {
        forum::left(c);
    }
    {
        let mut s = lock(&c.store);
        match closed {
            Some(ch) => s.close_channel(ch),
            None => s.set_viewed([None; 2]),
        }
    }
    threads::leave(c);
    c.release_emptied();
    c.refresh_channels();
    c.refresh_files();
    image_rest::arm(c);
    sidebar::set_pair(None);
    c.window.invoke_focus_composer();
    Timer::single_shot(SETTLE, crate::system::compact_heap);
}

/// El otro lado ya no se puede ver (permisos, canal borrado): se cierra.
pub(super) fn enforce_idle(c: &Controller) {
    let Some(ch) = idle_open(c).filter(|&ch| !visiting(c) && !c.can_open(ch)) else {
        return;
    };
    close(c, 1 - side(c));
    // Como al perder el acceso con un solo chat: sin borrador.
    c.drafts.borrow_mut().retain(|d| d.0 != ch);
}

/// Cambió la conversación del lado activo: el historial de las dos se queda
/// en memoria y la pareja se recuerda.
pub(super) fn changed(c: &Controller) {
    if !split(c) {
        return;
    }
    let open = c.state.borrow().open;
    lock(&c.store).set_viewed([open, idle_open(c)]);
    remember(c);
}

/// El foro se abrió en el lado activo.
pub(super) fn page_opened(c: &Controller) {
    if !page_here(c) && idle_open(c).is_none() {
        // Solo hay un foro a la vez: el otro lado se queda sin el suyo.
        in_idle(c, || c.window.set_empty_text(t!(PICK_ONE).into()));
    }
    c.panes.page.set(side(c));
    ui(c).set_page_side(i32::from(side(c) == 1));
}

/// El foro abierto es del lado activo (o hay un solo chat).
pub(super) fn page_here(c: &Controller) -> bool {
    !split(c) || c.panes.page.get() == side(c)
}

// ------------------------------------------------------------- recordarlos

fn remember(c: &Controller) {
    let open = c.state.borrow().open;
    let (Some(a), Some(b)) = (open, idle_open(c)) else {
        return;
    };
    let (main, second) = if side(c) == 0 { (a, b) } else { (b, a) };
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
        a.shown.push_back("9".into());
        swap_state(&mut a, &mut b);
        assert_eq!((a.open, b.open), (Some(2), Some(1)));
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

    /// La ventana cambia de lado y vuelve sin perder nada, con su borrador,
    /// y por debajo de 900 px solo se ve el activo.
    #[test]
    fn the_window_shows_each_side_in_its_place() {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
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
        // Canales 72 + 240: a la derecha de 312 empieza el chat.
        assert_eq!(w.invoke_pane_at(330., 300.), 0);
        assert_eq!(w.invoke_pane_at(1080., 300.), 1);
        assert_eq!(w.invoke_pane_at(100., 300.), -1);
        assert_eq!(w.invoke_pane_at(1080., 20.), -1, "la cabecera es común");
        g.set_flipped(true);
        assert_eq!(w.invoke_pane_at(330., 300.), 1);
        g.set_flipped(false);

        let (old, idle) = (view(&w), g.get_idle());
        assert!(old == view_of_same(&w) && old != idle);
        g.set_idle(old.clone());
        show(&w, idle.clone());
        g.set_active(1);
        tick();
        assert_eq!(w.get_channel_title(), "dos");
        assert_eq!(g.get_draft_main(), "borrador uno");
        assert_eq!(g.get_draft_side(), "borrador dos");
        assert!(view(&w) == idle && g.get_idle() == old);

        w.window().set_size(slint::LogicalSize::new(760., 700.));
        tick();
        assert!(!w.get_dual());
        assert_eq!(w.invoke_pane_at(400., 300.), 1, "solo el activo");
    }

    fn view_of_same(w: &AppWindow) -> PaneView {
        view(w)
    }
}
