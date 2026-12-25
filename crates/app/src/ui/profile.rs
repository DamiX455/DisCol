//! «Mi perfil» y el estado: el panel de usuario al pie de los canales, el
//! menú de estado y el editor del perfil.
//!
//! Memoria: el editor solo guarda el perfil leído (textos y hashes), las
//! vistas previas al tamaño en pantalla y, mientras no se guarde o
//! descarte, el data URI ya escalado de la imagen elegida. Todo se suelta
//! al cerrar el editor.

use std::rc::Rc;

use dl_core::cdn;
use dl_core::presence::{CustomStatus, Status};
use dl_core::profile::{self as prof, ImageChange, Profile, ProfileFields, ProfileSave};
use slint::{ComponentHandle, Image, SharedString};

use super::{Controller, ImageReq, current, initials, lock, now_ms, side_key, slint_color};
use crate::ProfileView;
use crate::bridge::{ImageKey, UiCommand, UiUpdate};
use crate::profile_image::{self, Kind};

/// Avatar del panel de usuario y del editor (px lógicos).
const PANEL_AVATAR: u32 = 32;

thread_local! {
    static EXPIRY: slint::Timer = slint::Timer::default();
}

fn schedule_expiry(owner: u64, deadline: Option<u64>) {
    EXPIRY.with(|timer| {
        timer.stop();
        let Some(deadline) = deadline else {
            return;
        };
        let wait = deadline.saturating_sub(now_ms()).min(86_400_000);
        timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(wait),
            move || {
                let Some(c) = current() else {
                    return;
                };
                if now_ms() < deadline {
                    schedule_expiry(owner, Some(deadline));
                } else {
                    c.command(UiCommand::ExpirePresence { owner, deadline });
                }
            },
        );
    });
}
pub(super) const CARD_AVATAR: u32 = 80;
/// Banner de la tarjeta de vista previa (px lógicos).
const CARD_BANNER: (u32, u32) = (300, 120);
/// Tamaño pedido al CDN para los avatares.
const AVATAR_URL_SIZE: u32 = 128;

const SAVING: &str = "Guardando…";
const SAVED: &str = "Perfil guardado.";
const NO_CHANGES: &str = "No hay cambios que guardar.";
const PREPARING: &str = "Preparando la imagen…";
const QUEUE_BUSY: &str = "Demasiadas acciones seguidas, espera un momento.";

/// Caducidad elegida en el menú de estado: 0 nunca, 1 30 min, 2 1 h,
/// 3 4 h, 4 hasta el final del día local, −1 a −24 horas a medida. `offset_min`: zona horaria.
pub fn expiry_ms(choice: i32, now_ms: u64, offset_min: i32) -> Option<u64> {
    const MIN: u64 = 60_000;
    const DAY: i64 = 86_400_000;
    match choice {
        -24..=-1 => now_ms.checked_add(u64::from(choice.unsigned_abs()) * 60 * MIN),
        1 => Some(now_ms + 30 * MIN),
        2 => Some(now_ms + 60 * MIN),
        3 => Some(now_ms + 240 * MIN),
        4 => {
            let off = i64::from(offset_min) * 60_000;
            let local = now_ms as i64 + off;
            let end = (local.div_euclid(DAY) + 1) * DAY - off;
            u64::try_from(end).ok()
        }
        _ => None,
    }
}

/// Lo que muestra el panel: emoji y texto del estado si sigue vigente.
pub fn shown_custom(custom: Option<&CustomStatus>, now_ms: u64) -> (String, String) {
    match custom.filter(|c| c.active(now_ms)) {
        // Uno de servidor no se puede pintar como texto: su nombre.
        Some(c) if c.emoji_id.is_some() => (c.text.clone(), format!(":{}:", c.emoji)),
        Some(c) => (c.text.clone(), c.emoji.clone()),
        None => (String::new(), String::new()),
    }
}

/// El id del emoji de servidor actual si el formulario no lo ha cambiado.
fn kept_emoji(old: Option<&CustomStatus>, typed: &str) -> Option<u64> {
    let old = old?;
    (typed.trim().trim_matches(':') == old.emoji).then_some(old.emoji_id)?
}

fn hex_or_empty(c: Option<u32>) -> SharedString {
    c.map(prof::to_hex).unwrap_or_default().into()
}

/// El perfil para la vista.
pub fn view_of(p: &Profile) -> ProfileView {
    let [primary, accent] = p
        .fields
        .theme_colors
        .map_or([None, None], |[a, b]| [Some(a), Some(b)]);
    ProfileView {
        name: p.fields.global_name.as_str().into(),
        username: p.username.as_str().into(),
        bio: p.fields.bio.as_str().into(),
        pronouns: p.fields.pronouns.as_str().into(),
        accent: hex_or_empty(p.fields.accent_color),
        theme_primary: hex_or_empty(primary),
        theme_accent: hex_or_empty(accent),
        nitro: p.nitro,
    }
}

/// Lo editado en la vista, como campos de Discord. Un tema necesita los
/// dos colores.
pub fn fields_of(v: &ProfileView) -> ProfileFields {
    let theme = match (
        prof::parse_hex(&v.theme_primary),
        prof::parse_hex(&v.theme_accent),
    ) {
        (Some(a), Some(b)) => Some([a, b]),
        _ => None,
    };
    ProfileFields {
        global_name: v.name.trim().to_owned(),
        bio: v.bio.to_string(),
        pronouns: v.pronouns.trim().to_owned(),
        accent_color: prof::parse_hex(&v.accent),
        theme_colors: theme,
    }
}

#[derive(Default)]
pub(super) struct ProfileState {
    /// El perfil detrás del editor: el de Discord o, mientras llega, lo
    /// que dio READY.
    loaded: Option<Profile>,
    avatar: ImageChange,
    banner: ImageChange,
    /// Vistas previas de las imágenes elegidas (tamaño en pantalla).
    avatar_preview: Option<Image>,
    banner_preview: Option<Image>,
    /// Sube al abrir y cerrar: una imagen elegida para un editor ya
    /// cerrado se tira.
    session: u64,
    epoch: i32,
    /// Campos que se están guardando.
    saving: Option<ProfileFields>,
    open: bool,
}

/// Conecta los callbacks del panel, del menú de estado y del editor.
pub(super) fn connect(ctrl: &Rc<Controller>) {
    let w = &ctrl.window;
    w.on_hex_color(|h| prof::parse_hex(&h).map_or(slint::Color::default(), slint_color));
    w.on_normalize_hex(|h| {
        prof::parse_hex(&h)
            .map(prof::to_hex)
            .unwrap_or_default()
            .into()
    });

    let weak = Rc::downgrade(ctrl);
    let with = move |f: &dyn Fn(&Controller)| {
        if let Some(c) = weak.upgrade() {
            f(&c);
        }
    };
    let on = with.clone();
    w.on_open_profile(move || on(&open));
    let on = with.clone();
    w.on_profile_close(move || on(&close));
    let on = with.clone();
    w.on_profile_discard(move || on(&discard));
    let on = with.clone();
    w.on_profile_pick_avatar(move || on(&|c| pick(c, Kind::Avatar)));
    let on = with.clone();
    w.on_profile_pick_banner(move || on(&|c| pick(c, Kind::Banner)));
    let on = with.clone();
    w.on_profile_remove_avatar(move || on(&|c| remove(c, Kind::Avatar)));
    let on = with.clone();
    w.on_profile_remove_banner(move || on(&|c| remove(c, Kind::Banner)));
    let on = with.clone();
    w.on_profile_save(move |view| on(&|c| save(c, &view)));
    let on = with.clone();
    w.on_set_status(move |s| {
        on(&|c| {
            if let Some(status) = Status::parse(&s) {
                let custom = lock(&c.store).my_custom_status().cloned();
                let custom = custom.filter(|cs| cs.active(now_ms()));
                set_presence(c, status, custom);
            }
        })
    });
    let on = with.clone();
    w.on_save_custom_status(move |text, emoji, expiry| {
        on(&|c| {
            let now = now_ms();
            let custom = CustomStatus {
                text: text.to_string(),
                emoji_id: kept_emoji(lock(&c.store).my_custom_status(), &emoji),
                emoji: emoji.trim().trim_matches(':').to_owned(),
                expires_at_ms: expiry_ms(expiry, now, c.offset_min),
            }
            .clean();
            let status = current_status(c);
            set_presence(c, status, (!custom.is_empty()).then_some(custom));
        })
    });
    let on = with;
    w.on_clear_custom_status(move || on(&|c| set_presence(c, current_status(c), None)));
}

fn current_status(c: &Controller) -> Status {
    Status::parse(lock(&c.store).my_status()).unwrap_or_default()
}

/// El estado de la cuenta: 0 en línea, 1 ausente, 2 no molestar,
/// 3 invisible.
pub(super) fn status_index(c: &Controller) -> u8 {
    current_status(c) as u8
}

/// Como elegirlo en el menú: el estado personalizado se conserva.
pub(super) fn set_status_index(c: &Controller, i: u8) {
    let status = match i {
        0 => Status::Online,
        1 => Status::Idle,
        2 => Status::Dnd,
        _ => Status::Invisible,
    };
    if status != current_status(c) {
        let custom = lock(&c.store).my_custom_status().cloned();
        set_presence(c, status, custom.filter(|cs| cs.active(now_ms())));
    }
}

fn set_presence(c: &Controller, status: Status, custom: Option<CustomStatus>) {
    c.command(UiCommand::SetPresence { status, custom });
}

/// Respuestas de la red que tocan al perfil o al estado. `false`: no era
/// de aquí.
pub(super) fn on_update(c: &Controller, update: &UiUpdate) -> bool {
    match update {
        UiUpdate::Profile(p) => {
            let mut st = c.profile.borrow_mut();
            st.loaded = Some((**p).clone());
            st.epoch = st.epoch.wrapping_add(1);
            let (view, epoch) = (view_of(p), st.epoch);
            drop(st);
            c.window.set_profile(view);
            c.window.set_profile_epoch(epoch);
            c.window.set_profile_loading(false);
            refresh_images(c);
        }
        UiUpdate::ProfileSaved => {
            let mut st = c.profile.borrow_mut();
            if let (Some(saved), Some(p)) = (st.saving.take(), st.loaded.as_mut()) {
                p.fields = saved;
            }
            st.avatar = ImageChange::Keep;
            st.banner = ImageChange::Keep;
            st.epoch = st.epoch.wrapping_add(1);
            let view = st.loaded.as_ref().map(view_of);
            let (open, epoch) = (st.open, st.epoch);
            drop(st);
            c.window.set_profile_busy(false);
            c.window.set_profile_images_changed(false);
            c.window.set_profile_status(t!(SAVED).into());
            if let Some(view) = view {
                c.window.set_profile(view);
                c.window.set_profile_epoch(epoch);
            }
            // Los hashes nuevos de avatar y banner.
            if open {
                c.command(UiCommand::LoadProfile);
            }
        }
        UiUpdate::ProfileFailed(text) => {
            c.profile.borrow_mut().saving = None;
            c.window.set_profile_busy(false);
            c.window.set_profile_loading(false);
            c.window.set_profile_status(SharedString::new());
            c.window.set_profile_error(text.as_str().into());
        }
        UiUpdate::Me => refresh_me(c),
        _ => return false,
    }
    true
}

/// Lo que READY sabe de nosotros, hasta que llega el perfil.
fn from_store(c: &Controller) -> Profile {
    let s = lock(&c.store);
    let me = s.me();
    Profile {
        fields: ProfileFields {
            global_name: me.global_name.as_deref().unwrap_or("").to_owned(),
            ..ProfileFields::default()
        },
        username: me.username.to_string(),
        avatar: me.avatar.as_deref().map(str::to_owned),
        banner: None,
        nitro: false,
    }
}

fn open(c: &Controller) {
    let mut st = c.profile.borrow_mut();
    if st.loaded.is_none() {
        st.loaded = Some(from_store(c));
    }
    st.session = st.session.wrapping_add(1);
    st.epoch = st.epoch.wrapping_add(1);
    st.open = true;
    st.avatar = ImageChange::Keep;
    st.banner = ImageChange::Keep;
    let view = st.loaded.as_ref().map(view_of).unwrap_or_default();
    let epoch = st.epoch;
    drop(st);
    let w = &c.window;
    w.set_profile(view);
    w.set_profile_epoch(epoch);
    w.set_profile_images_changed(false);
    w.set_profile_busy(false);
    w.set_profile_error(SharedString::new());
    w.set_profile_status(SharedString::new());
    w.set_profile_loading(true);
    w.set_profile_open(true);
    refresh_images(c);
    if !c.command(UiCommand::LoadProfile) {
        w.set_profile_loading(false);
    }
}

/// Cierra (o ya se cerró) el editor: suelta las imágenes elegidas y las
/// vistas previas.
fn close(c: &Controller) {
    {
        let mut st = c.profile.borrow_mut();
        st.session = st.session.wrapping_add(1);
        st.open = false;
        st.avatar = ImageChange::Keep;
        st.banner = ImageChange::Keep;
        st.avatar_preview = None;
        st.banner_preview = None;
    }
    let w = &c.window;
    w.set_profile_open(false);
    w.set_profile_avatar(Image::default());
    w.set_profile_banner(Image::default());
    w.set_profile_images_changed(false);
    w.set_profile_error(SharedString::new());
    w.set_profile_status(SharedString::new());
}

fn discard(c: &Controller) {
    {
        let mut st = c.profile.borrow_mut();
        st.avatar = ImageChange::Keep;
        st.banner = ImageChange::Keep;
        st.avatar_preview = None;
        st.banner_preview = None;
    }
    c.window.set_profile_images_changed(false);
    c.window.set_profile_error(SharedString::new());
    c.window.set_profile_status(SharedString::new());
    refresh_images(c);
}

fn remove(c: &Controller, kind: Kind) {
    {
        let mut st = c.profile.borrow_mut();
        match kind {
            Kind::Avatar => {
                st.avatar = ImageChange::Remove;
                st.avatar_preview = None;
            }
            Kind::Banner => {
                st.banner = ImageChange::Remove;
                st.banner_preview = None;
            }
        }
    }
    c.window.set_profile_images_changed(true);
    c.window.set_profile_error(SharedString::new());
    refresh_images(c);
}

/// El color del avatar en la vista previa, como en la ficha.
fn tint_preview(c: &Controller, avatar: &Image) {
    let g = c.window.global::<crate::Person>();
    let tint = avatar
        .to_rgba8()
        .filter(|_| g.get_tint_on())
        .and_then(|px| crate::theme_image::dominant(px.as_bytes()));
    g.set_has_my_tint(tint.is_some());
    if let Some(t) = tint {
        let [fill, ink] = super::card::tint_colors(c, t);
        g.set_my_tint(fill);
        g.set_my_tint_ink(ink);
    }
}

/// Píxeles de la vista previa para `kind` a esta escala.
pub(super) fn preview_size(kind: Kind, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let px = |v: u32| ((v as f32 * scale).ceil() as u32).max(1);
    match kind {
        Kind::Avatar => (px(CARD_AVATAR), px(CARD_AVATAR)),
        Kind::Banner => (px(CARD_BANNER.0), px(CARD_BANNER.1)),
    }
}

fn pick(c: &Controller, kind: Kind) {
    let owner = crate::system::native_hwnd(c.window.window());
    let preview = preview_size(kind, c.scale());
    let session = c.profile.borrow().session;
    let generation = c.generation;
    let title = match kind {
        Kind::Avatar => t!("Elegir avatar"),
        Kind::Banner => t!("Elegir banner"),
    };
    let opened = crate::files::pick_image(owner, title, move |path| {
        if let Some(path) = path {
            // Decodificar y escalar aquí, en el hilo del selector.
            prepare_here(generation, session, kind, &path, preview);
        }
    });
    if !opened {
        c.window
            .set_profile_error(t!("No se pudo abrir el selector de archivos.").into());
    }
}

/// Prepara `path` en el hilo actual (nunca el de Slint) y entrega el
/// resultado al editor que lo pidió.
fn prepare_here(
    generation: u64,
    session: u64,
    kind: Kind,
    path: &std::path::Path,
    preview: (u32, u32),
) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            c.window.set_profile_status(t!(PREPARING).into());
        }
    });
    let result = profile_image::prepare(path, kind, preview);
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(c) = current().filter(|c| c.generation == generation) {
            image_ready(&c, session, kind, result);
        }
    });
}

/// Acciones de la app falsa (capturas sin clics).
#[allow(dead_code)] // solo la app falsa
#[derive(Debug, Clone, Copy)]
pub enum ProfileScript {
    Open,
    StatusMenu,
    /// Una imagen generada como si se eligiera: `true` banner.
    Picture(bool),
    /// Un tema de perfil y un color de acento.
    Theme,
    Save,
    Status(&'static str),
}

#[allow(dead_code)] // solo la app falsa
pub fn profile_script(action: ProfileScript, picture: fn(bool) -> std::path::PathBuf) {
    let Some(c) = current() else { return };
    match action {
        ProfileScript::Open => open(&c),
        ProfileScript::StatusMenu => c.window.set_status_open(true),
        ProfileScript::Picture(banner) => {
            let kind = if banner { Kind::Banner } else { Kind::Avatar };
            let preview = preview_size(kind, c.scale());
            let (generation, session) = (c.generation, c.profile.borrow().session);
            std::thread::spawn(move || {
                prepare_here(generation, session, kind, &picture(banner), preview);
            });
        }
        ProfileScript::Theme => {
            let mut view = c.window.get_profile();
            view.theme_primary = "#1e1f3a".into();
            view.theme_accent = "#5865f2".into();
            view.accent = "#eb459e".into();
            // Como si se hubiera elegido en el editor: pasa por la vista.
            c.window.set_profile(view);
            let epoch = c.window.get_profile_epoch().wrapping_add(1);
            c.window.set_profile_epoch(epoch);
        }
        ProfileScript::Save => {
            let view = c.window.get_profile();
            let mut view = view;
            view.bio = tf!("{} (editado)", view.bio).into();
            save(&c, &view);
        }
        ProfileScript::Status(s) => {
            if let Some(status) = Status::parse(s) {
                let custom = lock(&c.store).my_custom_status().cloned();
                set_presence(&c, status, custom);
            }
        }
    }
}

fn image_ready(
    c: &Controller,
    session: u64,
    kind: Kind,
    result: Result<profile_image::Prepared, &'static str>,
) {
    let mut st = c.profile.borrow_mut();
    if st.session != session || !st.open {
        return;
    }
    let w = &c.window;
    w.set_profile_status(SharedString::new());
    match result {
        Ok(p) => {
            let image = Image::from_rgba8(p.preview);
            match kind {
                Kind::Avatar => {
                    st.avatar = ImageChange::Set(p.data_uri);
                    st.avatar_preview = Some(image.clone());
                    tint_preview(c, &image);
                    w.set_profile_avatar(image);
                }
                Kind::Banner => {
                    st.banner = ImageChange::Set(p.data_uri);
                    st.banner_preview = Some(image.clone());
                    w.set_profile_banner(image);
                }
            }
            w.set_profile_images_changed(true);
            w.set_profile_error(SharedString::new());
        }
        Err(text) => w.set_profile_error(text.into()),
    }
}

fn save(c: &Controller, view: &ProfileView) {
    let mut st = c.profile.borrow_mut();
    let old = st
        .loaded
        .as_ref()
        .map(|p| p.fields.clone())
        .unwrap_or_default();
    let save = ProfileSave {
        old,
        new: fields_of(view),
        avatar: st.avatar.clone(),
        banner: st.banner.clone(),
    };
    let w = &c.window;
    w.set_profile_error(SharedString::new());
    match prof::save_requests(&save) {
        Err(e) => {
            w.set_profile_error(e.text().into());
            return;
        }
        Ok(r) if r.is_empty() => {
            w.set_profile_status(t!(NO_CHANGES).into());
            return;
        }
        Ok(_) => {}
    }
    st.saving = Some(save.new.clone());
    drop(st);
    w.set_profile_busy(true);
    w.set_profile_status(t!(SAVING).into());
    if !c.command(UiCommand::SaveProfile(Box::new(save))) {
        c.profile.borrow_mut().saving = None;
        w.set_profile_busy(false);
        w.set_profile_status(SharedString::new());
        w.set_profile_error(t!(QUEUE_BUSY).into());
    }
}

/// Avatar de `side` px lógicos, de la caché o pedido.
pub(super) fn avatar_req(user: u64, hash: &str, side: u32, scale: f32) -> Option<ImageReq> {
    let px = super::scaled(side, scale);
    Some(ImageReq {
        url: cdn::avatar(user, hash, AVATAR_URL_SIZE.max(px))?,
        key: ImageKey::VoiceAvatar(user, hash.into(), side_key(px)),
        w: px,
        h: px,
    })
}

pub(super) fn banner_req(user: u64, hash: &str, scale: f32) -> Option<ImageReq> {
    let (w, h) = preview_size(Kind::Banner, scale);
    Some(ImageReq {
        url: cdn::banner(user, hash, 512)?,
        key: ImageKey::Banner(user, hash.into(), side_key(w)),
        w,
        h,
    })
}

/// La imagen de `req` si ya está decodificada; si no, se pide.
pub(super) fn cached_or_ask(
    c: &Controller,
    req: Option<ImageReq>,
    wanted: &mut Vec<ImageReq>,
) -> Image {
    let Some(req) = req else {
        return Image::default();
    };
    match c.images.borrow_mut().get(&req.key) {
        Some(px) => px.image(),
        None => {
            wanted.push(req);
            Image::default()
        }
    }
}

/// Panel de usuario: nombre, estado y avatar de la Store.
pub(super) fn refresh_me(c: &Controller) {
    let (id, name, status, custom) = {
        let s = lock(&c.store);
        let me = s.me();
        (
            me.id,
            me.display_name().to_owned(),
            s.my_status(),
            s.my_custom_status().cloned(),
        )
    };
    if id == 0 {
        return;
    }
    let w = &c.window;
    w.set_me_name(super::extras::masked(c, &name).into());
    w.set_me_initials(initials(&name).into());
    w.set_me_status(status.into());
    schedule_expiry(id, custom.as_ref().and_then(|v| v.expires_at_ms));
    let (text, emoji) = shown_custom(custom.as_ref(), now_ms());
    w.set_me_custom_text(super::extras::masked(c, &text).into());
    w.set_me_custom_emoji(emoji.into());
    super::rich::own_changed();
    refresh_images(c);
}

/// Imágenes del panel y del editor (después de cada lote de imágenes y
/// de cada cambio de perfil).
pub(super) fn refresh_images(c: &Controller) {
    let scale = c.scale();
    let (id, hash) = {
        let s = lock(&c.store);
        (s.me().id, s.me().avatar.clone())
    };
    if id == 0 {
        return;
    }
    let mut wanted = Vec::new();
    let req = hash
        .as_deref()
        .and_then(|h| avatar_req(id, h, PANEL_AVATAR, scale));
    let panel = cached_or_ask(c, req, &mut wanted);
    c.window.set_me_avatar(panel);
    let st = c.profile.borrow();
    if st.open {
        let avatar = match (&st.avatar, &st.avatar_preview) {
            (ImageChange::Set(_), Some(img)) => img.clone(),
            (ImageChange::Remove, _) => Image::default(),
            _ => {
                let req = hash
                    .as_deref()
                    .and_then(|h| avatar_req(id, h, CARD_AVATAR, scale));
                cached_or_ask(c, req, &mut wanted)
            }
        };
        let banner = match (&st.banner, &st.banner_preview) {
            (ImageChange::Set(_), Some(img)) => img.clone(),
            (ImageChange::Remove, _) => Image::default(),
            _ => {
                let hash = st.loaded.as_ref().and_then(|p| p.banner.clone());
                let req = hash.as_deref().and_then(|h| banner_req(id, h, scale));
                cached_or_ask(c, req, &mut wanted)
            }
        };
        drop(st);
        tint_preview(c, &avatar);
        c.window.set_profile_avatar(avatar);
        c.window.set_profile_banner(banner);
    } else {
        drop(st);
    }
    c.request(wanted);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_choices() {
        let now = 1_700_000_000_000u64;
        assert_eq!(expiry_ms(0, now, 0), None);
        assert_eq!(expiry_ms(-7, now, 0), Some(now + 7 * 3_600_000));
        assert_eq!(expiry_ms(-24, now, -300), Some(now + 86_400_000));
        assert_eq!(expiry_ms(-25, now, 0), None);
        assert_eq!(expiry_ms(1, now, 0), Some(now + 30 * 60_000));
        assert_eq!(expiry_ms(3, now, 0), Some(now + 4 * 3_600_000));
        // «Hoy»: medianoche local (UTC-5) después de `now`.
        let end = expiry_ms(4, now, -300).unwrap();
        assert!(end > now && end - now <= 86_400_000);
        assert_eq!((end as i64 - 300 * 60_000).rem_euclid(86_400_000), 0);
    }

    #[test]
    fn custom_status_shown_only_while_active() {
        let c = CustomStatus {
            text: "Hola".into(),
            emoji: "🔥".into(),
            emoji_id: None,
            expires_at_ms: Some(10),
        };
        assert_eq!(shown_custom(Some(&c), 5), ("Hola".into(), "🔥".into()));
        assert_eq!(shown_custom(Some(&c), 10), (String::new(), String::new()));
        assert_eq!(shown_custom(None, 0), (String::new(), String::new()));
    }

    #[test]
    fn a_server_emoji_survives_editing_the_text() {
        let old = CustomStatus {
            emoji: "pepe".into(),
            emoji_id: Some(5),
            ..Default::default()
        };
        let shown = shown_custom(Some(&old), 0).1;
        assert_eq!(shown, ":pepe:");
        assert_eq!(kept_emoji(Some(&old), &shown), Some(5));
        assert_eq!(kept_emoji(Some(&old), "🔥"), None);
        assert_eq!(kept_emoji(None, ":pepe:"), None);
    }

    #[test]
    fn view_round_trip() {
        let p = Profile {
            fields: ProfileFields {
                global_name: "Nico".into(),
                bio: "Hola\nmundo".into(),
                pronouns: "él".into(),
                accent_color: Some(0x5865F2),
                theme_colors: Some([0x111111, 0x222222]),
            },
            username: "nico".into(),
            avatar: None,
            banner: None,
            nitro: true,
        };
        let v = view_of(&p);
        assert_eq!(v.accent, "#5865f2");
        assert_eq!(v.theme_primary, "#111111");
        assert_eq!(fields_of(&v), p.fields);
        // Un tema a medias no se envía.
        let half = ProfileView {
            theme_accent: SharedString::new(),
            ..v
        };
        assert_eq!(fields_of(&half).theme_colors, None);
    }
}
