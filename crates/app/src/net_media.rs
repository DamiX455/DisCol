//! Red de los mensajes de voz, del selector (GIF, stickers) y del
//! soundboard. Corre al lado de las demás órdenes: una subida o una
//! descarga lenta nunca retrasa un mensaje.

use std::sync::atomic::{AtomicU64, Ordering};

use dl_core::media::{self, Effect};

use super::*;
use crate::images::Loader;
use crate::{audio_prefs, soundboard};

/// Órdenes en espera; de ahí en adelante se descartan con aviso.
const QUEUE: usize = 16;
/// Descargas a la vez (miniaturas de GIF).
const DOWNLOADS: usize = 4;
/// Sonidos de otros en espera de su archivo.
const EFFECTS: usize = 8;
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaOp {
    /// Una lista (GIF, stickers, sonidos): responde con `MediaReply::List`.
    List { tag: u32, req: rest::Request },
    /// Un archivo del CDN o la miniatura de un GIF: `MediaReply::File`.
    /// `sticky`: `DropFiles` no la cancela.
    File {
        tag: u32,
        url: String,
        max: usize,
        sticky: bool,
    },
    /// Ya no interesa ninguna descarga pedida (se cerró el selector).
    DropFiles,
    Sticker {
        channel: u64,
        sticker: u64,
        reply_to: Option<u64>,
    },
    /// Mensaje de voz: `MediaReply::Note`.
    Note {
        channel: u64,
        ogg: Arc<[u8]>,
        ms: u32,
        wave: Vec<u8>,
        reply_to: Option<u64>,
    },
    /// Hacer sonar algo del soundboard en el canal de voz.
    Sound {
        channel: u64,
        sound: u64,
        guild: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaReply {
    List {
        tag: u32,
        body: Result<Vec<u8>, String>,
    },
    File {
        tag: u32,
        body: Option<Arc<[u8]>>,
    },
    /// Enviado, o por qué no.
    Note(Result<(), String>),
}

/// Lo que entra en [`run`].
#[derive(Debug)]
pub enum Job {
    Op(MediaOp),
    /// Alguien hizo sonar algo en un canal de voz.
    Effect(Effect),
}

/// Sin tope propio: las órdenes ya vienen de una cola acotada, se reparten
/// al momento y los efectos que no caben en la suya se descartan.
pub type Jobs = mpsc::UnboundedSender<Job>;

pub fn channel() -> (Jobs, mpsc::UnboundedReceiver<Job>) {
    mpsc::unbounded_channel()
}

/// `VOICE_CHANNEL_EFFECT_SEND` del gateway: solo el de nuestra llamada.
pub(super) fn effect(data: &RawValue, active: u64, jobs: &Jobs) {
    if let Some(e) = media::parse_effect(data.get())
        && e.channel == active
    {
        let _ = jobs.send(Job::Effect(e));
    }
}

/// A qué volumen suena, o `None` si no debe oírse.
fn gain(e: &Effect) -> Option<f32> {
    let board = audio_prefs::board_gain()?;
    let gain = board * audio_prefs::user_gain(e.user) * f32::from(e.volume) / 100.;
    (gain > 0.).then_some(gain)
}

/// Reparte el trabajo en tres colas independientes. Solo acaba si el token
/// dejó de valer.
pub(super) async fn run(
    mut rest: Rest,
    loader: Option<Loader>,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    store: &Mutex<Store>,
    shared: &voice::Shared,
    emit: Emit<'_>,
) -> Exit {
    let (api_tx, api_rx) = mpsc::channel(QUEUE);
    let (note_tx, note_rx) = mpsc::channel(1);
    let (file_tx, file_rx) = mpsc::unbounded_channel();
    let (effect_tx, effect_rx) = mpsc::channel(EFFECTS);
    let wanted = AtomicU64::new(0);
    let split = async {
        while let Some(job) = jobs.recv().await {
            match job {
                Job::Op(MediaOp::DropFiles) => {
                    wanted.fetch_add(1, Ordering::Relaxed);
                }
                Job::Op(MediaOp::File {
                    tag,
                    url,
                    max,
                    sticky,
                }) => {
                    let epoch = (!sticky).then(|| wanted.load(Ordering::Relaxed));
                    let _ = file_tx.send(File {
                        epoch,
                        tag,
                        url,
                        max,
                    });
                }
                Job::Effect(e) => {
                    // Muchos a la vez: los que no caben no suenan.
                    let _ = effect_tx.try_send(e);
                }
                Job::Op(op @ MediaOp::Note { .. }) => {
                    if note_tx.try_send(op).is_err() {
                        emit(note_failed(t!("Ya se está enviando otro mensaje de voz.")));
                    }
                }
                Job::Op(op) => {
                    let tag = list_tag(&op);
                    if api_tx.try_send(op).is_err()
                        && let Some(tag) = tag
                    {
                        emit(UiUpdate::Media(MediaReply::List {
                            tag,
                            body: Err(t!("hay demasiadas peticiones en espera").into()),
                        }));
                    }
                }
            }
        }
        std::future::pending::<Exit>().await
    };
    let mut notes = rest.sibling();
    tokio::select! {
        e = split => e,
        e = api_loop(&mut rest, api_rx, store, emit) => e,
        e = note_loop(&mut notes, loader.clone(), note_rx, store, emit) => e,
        e = download_loop(loader, file_rx, effect_rx, &wanted, shared, emit) => e,
    }
}

fn list_tag(op: &MediaOp) -> Option<u32> {
    match op {
        MediaOp::List { tag, .. } => Some(*tag),
        _ => None,
    }
}

fn note_failed(text: &str) -> UiUpdate {
    UiUpdate::Media(MediaReply::Note(Err(text.into())))
}

async fn api_loop(
    rest: &mut Rest,
    mut ops: mpsc::Receiver<MediaOp>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
) -> Exit {
    // Otro origen que el de los textos: dos nonces iguales serían el mismo
    // mensaje para Discord.
    let mut nonce = 1 << 20;
    while let Some(op) = ops.recv().await {
        let (req, label) = match op {
            MediaOp::List { tag, req } => {
                let body = match rest.call(&req).await {
                    Ok(b) => Ok(b),
                    Err(NetError::Unauthorized) => return Exit::LoggedOut { requested: false },
                    Err(e) => Err(e.reason().to_string()),
                };
                emit(UiUpdate::Media(MediaReply::List { tag, body }));
                continue;
            }
            MediaOp::Sticker {
                channel,
                sticker,
                reply_to,
            } => {
                let nonce = next_nonce(&mut nonce);
                let req = media::send_sticker(channel, sticker, reply_to, nonce);
                let epoch = lock(store).epoch();
                match rest.call_detailed(&req).await {
                    Ok(body) => reconciled(store, emit, epoch, channel, None, &body),
                    Err(NetError::Unauthorized) => return Exit::LoggedOut { requested: false },
                    Err(e) => emit(UiUpdate::Error(tf!(
                        "No se pudo enviar el sticker: {}",
                        e.reason()
                    ))),
                }
                continue;
            }
            MediaOp::Sound {
                channel,
                sound,
                guild,
            } => (
                media::send_sound(channel, sound, guild),
                t!("No se pudo reproducir el sonido"),
            ),
            MediaOp::File { .. } | MediaOp::DropFiles | MediaOp::Note { .. } => continue,
        };
        match rest.call_detailed(&req).await {
            Ok(_) => {}
            Err(NetError::Unauthorized) => return Exit::LoggedOut { requested: false },
            Err(e) => emit(UiUpdate::Error(format!("{label}: {}", e.reason()))),
        }
    }
    std::future::pending().await
}

async fn note_loop(
    rest: &mut Rest,
    loader: Option<Loader>,
    mut ops: mpsc::Receiver<MediaOp>,
    store: &Mutex<Store>,
    emit: Emit<'_>,
) -> Exit {
    let mut nonce = 1 << 21;
    while let Some(op) = ops.recv().await {
        let MediaOp::Note {
            channel,
            ogg,
            ms,
            wave,
            reply_to,
        } = op
        else {
            continue;
        };
        let nonce = next_nonce(&mut nonce);
        let epoch = lock(store).epoch();
        let sent = async {
            let slot = rest
                .call_detailed(&media::note_slot(channel, ogg.len()))
                .await?;
            let slot = media::parse_slot(&slot).ok_or(NetError::BadResponse)?;
            let up = loader.as_ref().ok_or(NetError::BadResponse)?;
            if !up.upload(&slot.url, &ogg, UPLOAD_TIMEOUT).await {
                return Err(NetError::Files(t!("no se pudo subir la grabación")));
            }
            rest.call_detailed(&media::send_note(
                channel, &slot.name, ms, &wave, reply_to, nonce,
            ))
            .await
        };
        let result = match sent.await {
            Ok(body) => {
                reconciled(store, emit, epoch, channel, None, &body);
                Ok(())
            }
            Err(NetError::Unauthorized) => return Exit::LoggedOut { requested: false },
            Err(e) => Err(match e {
                NetError::Files(text) => text.to_owned(),
                e => e.reason().to_string(),
            }),
        };
        emit(UiUpdate::Media(MediaReply::Note(result)));
    }
    std::future::pending().await
}

struct File {
    /// `None`: no se cancela.
    epoch: Option<u64>,
    tag: u32,
    url: String,
    max: usize,
}

async fn download_loop(
    loader: Option<Loader>,
    mut files: mpsc::UnboundedReceiver<File>,
    mut effects: mpsc::Receiver<Effect>,
    wanted: &AtomicU64,
    shared: &voice::Shared,
    emit: Emit<'_>,
) -> Exit {
    let Some(loader) = loader else {
        return std::future::pending().await;
    };
    let loader = &loader;
    let download = async |f: File| {
        // Cerraron el selector: ni se baja ni se contesta.
        let current = || f.epoch.is_none_or(|e| e == wanted.load(Ordering::Relaxed));
        if !current() {
            return;
        }
        let body = loader.file(&f.url, f.max).await;
        if current() {
            emit(UiUpdate::Media(MediaReply::File { tag: f.tag, body }));
        }
    };
    let file_loop = async {
        let mut running = futures_util::stream::FuturesUnordered::new();
        loop {
            tokio::select! {
                job = files.recv(), if running.len() < DOWNLOADS => match job {
                    Some(f) => running.push(download(f)),
                    None => return std::future::pending::<Exit>().await,
                },
                Some(()) = running.next() => {}
            }
        }
    };
    let effect_loop = async {
        while let Some(e) = effects.recv().await {
            let Some(gain) = gain(&e) else {
                continue;
            };
            let data = match soundboard::file(e.sound) {
                Some(d) => Some(d),
                None => loader.file(&media::sound_url(e.sound), MAX_SOUND).await,
            };
            // Quizá se colgó mientras bajaba.
            if let Some(data) = data.filter(|_| shared.active.get() == e.channel) {
                soundboard::play(e.sound, data, gain);
            }
        }
        std::future::pending::<Exit>().await
    };
    tokio::select! {
        e = file_loop => e,
        e = effect_loop => e,
    }
}

/// Discord admite 512 KiB por sonido.
const MAX_SOUND: usize = 600 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_effects_of_our_call_count() {
        let (tx, mut rx) = channel();
        let raw = |s: &str| RawValue::from_string(s.to_owned()).unwrap();
        let e = raw(r#"{"channel_id":"5","user_id":"9","sound_id":1,"sound_volume":0.5}"#);
        effect(&e, 6, &tx);
        effect(&e, 0, &tx);
        effect(
            &raw(r#"{"channel_id":"5","user_id":"9","emoji":{"name":"x"}}"#),
            5,
            &tx,
        );
        assert!(rx.try_recv().is_err());
        effect(&e, 5, &tx);
        assert!(matches!(rx.try_recv(), Ok(Job::Effect(e)) if e.sound == 1 && e.volume == 50));
    }
}
