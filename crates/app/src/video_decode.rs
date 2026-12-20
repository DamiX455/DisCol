//! Vídeo entrante decodificado fuera de la app: `dl-video-helper.exe
//! --source decode` decodifica por hardware (DXVA, o por software si no hay)
//! y devuelve cada imagen ya escalada al panel. La app solo guarda dos
//! imágenes del tamaño del panel; nunca una de 1080p, 2K o 4K, ni el
//! decodificador (≈18 MB con OpenH264 dentro de la app).
//!
//! Un hilo propio lanza el auxiliar, escribe las unidades de acceso y lee
//! las imágenes, así el hilo de red nunca espera al pipe. Soltar el
//! [`DecodeClient`] cierra el canal; el hilo cierra el pipe y el Job, y el
//! auxiliar termina.
#![cfg(windows)]

#[allow(dead_code)]
#[path = "../../video-helper/src/dipc.rs"]
mod dipc;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    thread,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};

use crate::video::FrameRef;
pub use dipc::rotate;
use slint::SharedPixelBuffer;

/// Unidades de acceso en cola hacia el auxiliar. Si se llena, el receptor
/// descarta hasta el próximo IDR (como con la cola de la captura).
const QUEUE: usize = 6;
/// Imágenes del tamaño del panel: la que se ve y la siguiente.
const SLOTS: usize = 2;

/// Lo que llega del auxiliar.
#[derive(Debug)]
pub enum Decoded {
    Picture(FrameRef),
    /// Perdió la referencia: hay que pedir un IDR al emisor.
    Keyframe,
    /// Abrió el decodificador; `true` si es por hardware.
    Ready(bool),
    /// El auxiliar no arrancó o terminó: el receptor vuelve a la CPU.
    Failed(String),
}

/// Los cuartos de vuelta para verla derecha y la unidad de acceso.
type Unit = (u8, Vec<u8>);

pub struct DecodeClient {
    input: mpsc::Sender<Unit>,
    output: mpsc::Receiver<Decoded>,
    /// Panel en píxeles físicos: `ancho << 16 | alto`.
    panel: Arc<AtomicU32>,
    failed: bool,
}

/// Si hay que usar el auxiliar para decodificar. En las pruebas, solo con la
/// costura; en la app, si el ejecutable está junto a ella.
pub fn available() -> bool {
    #[cfg(test)]
    {
        seam::ENABLED.with(|e| e.get())
    }
    #[cfg(not(test))]
    {
        std::env::current_exe()
            .map(|exe| exe.with_file_name("dl-video-helper.exe").is_file())
            .unwrap_or(false)
    }
}

#[cfg(test)]
pub mod seam {
    use std::cell::Cell;
    thread_local! {
        pub static ENABLED: Cell<bool> = const { Cell::new(false) };
    }
}

fn pack((w, h): (u32, u32)) -> u32 {
    let w = w.clamp(1, u32::from(dipc::MAX_W));
    let h = h.clamp(1, u32::from(dipc::MAX_H));
    (w << 16) | h
}

impl DecodeClient {
    /// Lanza el auxiliar en segundo plano; las AU que lleguen mientras
    /// arranca esperan en la cola.
    pub fn start(panel: (u32, u32)) -> io::Result<Self> {
        let (input, rx) = mpsc::channel::<Unit>(QUEUE);
        let (tx, output) = mpsc::channel(2);
        let panel = Arc::new(AtomicU32::new(pack(panel)));
        let size = panel.clone();
        thread::Builder::new()
            .name("vídeo entrante".into())
            .spawn(move || {
                let reason = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(run(rx, tx.clone(), size)),
                    Err(e) => Err(e),
                };
                let reason = match reason {
                    Ok(()) => t!("el auxiliar de vídeo terminó").to_string(),
                    Err(e) => e.to_string(),
                };
                let _ = tx.try_send(Decoded::Failed(reason));
            })?;
        Ok(Self {
            input,
            output,
            panel,
            failed: false,
        })
    }

    pub fn set_panel(&self, panel: (u32, u32)) {
        self.panel.store(pack(panel), Ordering::Relaxed);
    }

    /// Encola una AU descifrada. `false` si la cola está llena (o el
    /// auxiliar ya no está): el receptor espera un IDR.
    pub fn push(&self, au: &[u8], turn: u8) -> bool {
        if au.is_empty() || au.len() > dipc::MAX_AU {
            return false;
        }
        match self.input.try_reserve() {
            Ok(slot) => {
                slot.send((turn, au.to_vec()));
                true
            }
            Err(_) => false,
        }
    }

    /// El siguiente evento del auxiliar. Tras `Failed` no vuelve a resolverse.
    pub async fn next(&mut self) -> Decoded {
        if self.failed {
            return std::future::pending().await;
        }
        match self.output.recv().await {
            Some(Decoded::Failed(reason)) => {
                self.failed = true;
                Decoded::Failed(reason)
            }
            Some(other) => other,
            None => {
                self.failed = true;
                Decoded::Failed(t!("el auxiliar de vídeo terminó").into())
            }
        }
    }
}

async fn run(
    input: mpsc::Receiver<Unit>,
    output: mpsc::Sender<Decoded>,
    panel: Arc<AtomicU32>,
) -> io::Result<()> {
    let (_job, mut pipe) = crate::share::open_helper(&["--source", "decode"]).await?;
    let (reader, writer) = tokio::io::split(&mut pipe);
    tokio::select! {
        r = write_aus(writer, input, &panel) => r,
        r = read_pictures(reader, &output) => r,
    }
}

async fn write_aus(
    mut writer: impl AsyncWrite + Unpin,
    mut input: mpsc::Receiver<Unit>,
    panel: &AtomicU32,
) -> io::Result<()> {
    while let Some((turn, au)) = input.recv().await {
        let size = panel.load(Ordering::Relaxed);
        let head = dipc::Header {
            kind: dipc::au(turn),
            w: (size >> 16) as u16,
            h: size as u16,
            len: au.len(),
        }
        .encode()?;
        writer.write_all(&head).await?;
        writer.write_all(&au).await?;
    }
    // La app soltó el cliente: fin ordenado.
    Ok(())
}

async fn read_pictures(
    mut reader: impl AsyncRead + Unpin,
    output: &mpsc::Sender<Decoded>,
) -> io::Result<()> {
    let mut pool: [Option<FrameRef>; SLOTS] = Default::default();
    let mut scratch = vec![0u8; 64 * 1024];
    loop {
        let mut head = [0u8; 4 + dipc::HEADER];
        reader.read_exact(&mut head).await?;
        let header = dipc::Header::parse(
            head[..4].try_into().expect("cuatro bytes"),
            head[4..].try_into().expect("cinco bytes"),
        )?;
        let event = match header.kind {
            dipc::PICTURE => {
                let (w, h) = (u32::from(header.w), u32::from(header.h));
                match free_slot(&mut pool, w, h) {
                    Some(frame) => {
                        let buffer = Arc::get_mut(frame).expect("hueco libre");
                        reader.read_exact(buffer.make_mut_bytes()).await?;
                        Decoded::Picture(Arc::clone(frame))
                    }
                    None => {
                        // La interfaz va atrasada: se tira esta imagen.
                        let mut left = header.len;
                        while left > 0 {
                            let n = left.min(scratch.len());
                            reader.read_exact(&mut scratch[..n]).await?;
                            left -= n;
                        }
                        continue;
                    }
                }
            }
            dipc::KEYFRAME => Decoded::Keyframe,
            dipc::READY => Decoded::Ready(header.w != 0),
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
        match output.try_send(event) {
            Ok(()) => {}
            // Llena: la imagen se pierde (su hueco vuelve a quedar libre).
            Err(mpsc::error::TrySendError::Full(_)) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
        }
    }
}

/// Un hueco que nadie más comparte, del tamaño pedido.
fn free_slot(pool: &mut [Option<FrameRef>; SLOTS], w: u32, h: u32) -> Option<&mut FrameRef> {
    let index = pool.iter_mut().position(|slot| match slot {
        None => true,
        Some(frame) => Arc::get_mut(frame).is_some(),
    })?;
    let slot = &mut pool[index];
    let fits = slot
        .as_ref()
        .is_some_and(|f| (f.width(), f.height()) == (w, h));
    if !fits {
        *slot = None;
        *slot = Some(Arc::new(SharedPixelBuffer::new(w, h)));
    }
    slot.as_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_free_slots_and_skips_busy_ones() {
        let mut pool: [Option<FrameRef>; SLOTS] = Default::default();
        let a = Arc::clone(free_slot(&mut pool, 4, 2).unwrap());
        let b = Arc::clone(free_slot(&mut pool, 4, 2).unwrap());
        assert!(!Arc::ptr_eq(&a, &b));
        // Los dos están prestados (en pantalla y en cola): no hay hueco.
        assert!(free_slot(&mut pool, 4, 2).is_none());
        drop(a);
        let c = free_slot(&mut pool, 8, 4).unwrap();
        assert_eq!((c.width(), c.height()), (8, 4));
    }

    #[test]
    fn panel_is_packed_and_capped() {
        assert_eq!(pack((1280, 720)), (1280 << 16) | 720);
        assert_eq!(pack((5000, 0)), (1920 << 16) | 1);
    }

    /// El protocolo de punta a punta con un «auxiliar» en memoria.
    #[test]
    fn reads_pictures_and_events_from_the_pipe() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut wire = Vec::new();
            let pic = dipc::Header {
                kind: dipc::PICTURE,
                w: 2,
                h: 1,
                len: 6,
            };
            wire.extend_from_slice(&pic.encode().unwrap());
            wire.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
            let key = dipc::Header {
                kind: dipc::KEYFRAME,
                w: 0,
                h: 0,
                len: 0,
            };
            wire.extend_from_slice(&key.encode().unwrap());
            let (tx, mut rx) = mpsc::channel(4);
            let result = read_pictures(&wire[..], &tx).await;
            // Fin del flujo tras los dos mensajes.
            assert!(result.is_err());
            match rx.recv().await {
                Some(Decoded::Picture(f)) => {
                    assert_eq!((f.width(), f.height()), (2, 1));
                    assert_eq!(f.as_bytes(), &[1, 2, 3, 4, 5, 6]);
                }
                other => panic!("{other:?}"),
            }
            assert!(matches!(rx.recv().await, Some(Decoded::Keyframe)));
            // Un tipo desconocido es un error de protocolo.
            let bad = [6u8, 0, 0, 0, 9, 1, 0, 1, 0];
            let err = read_pictures(&bad[..], &tx).await.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        });
    }
}
