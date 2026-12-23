//! Una prueba a petición del usuario. No hay sondeo con el panel cerrado.
use crate::{AppWindow, AudioSettings, Diagnostics, Settings, audio};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const TESTS: usize = 6;

fn busy(w: &AppWindow) -> bool {
    super::in_call() || w.global::<AudioSettings>().get_testing_mic()
}

pub(super) fn connect(w: &AppWindow) {
    let panel = w.global::<Diagnostics>();
    panel.set_results(ModelRc::new(VecModel::from(vec![
        SharedString::default();
        TESTS
    ])));
    let weak = w.as_weak();
    let timer = Rc::new(slint::Timer::default());
    let cancel = Rc::new(Cell::new(None::<oneshot::Sender<()>>));
    panel.on_run(move |index| {
        let Some(w) = weak.upgrade() else { return };
        let panel = w.global::<Diagnostics>();
        let rows = panel.get_results();
        let active = panel.get_running();
        if active >= 0 {
            cancel.take();
            timer.stop();
            rows.set_row_data(active as usize, t!("Prueba cancelada.").into());
            panel.set_running(-1);
            return;
        }
        let i = index as usize;
        if i >= TESTS { return; }
        if i < 2 && busy(&w) {
            rows.set_row_data(i, t!("Aviso. Finaliza la llamada o la escucha local antes de probar el audio.").into());
            return;
        }
        let (stop, cancelled) = oneshot::channel();
        let (send, mut result) = oneshot::channel();
        let worker = std::thread::Builder::new().name("diagnóstico".into()).spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async {
                tokio::select! {
                    biased;
                    _ = cancelled => (),
                    outcome = tokio::time::timeout(Duration::from_secs(8), run(i)) => {
                        let _ = send.send(outcome.unwrap_or_else(|_| t!("Falla. Se agotó el tiempo. Vuelve a probar en unos segundos.").into()));
                    }
                }
            });
            rt.shutdown_background();
        });
        if worker.is_err() {
            rows.set_row_data(i, t!("Falla. No se pudo iniciar la prueba. Cierra otras aplicaciones y reintenta.").into());
            return;
        }
        panel.set_running(index);
        rows.set_row_data(i, match i {
            0 => t!("Habla durante dos segundos."),
            1 => t!("Escucha el tono de prueba."),
            _ => t!("Comprobando…"),
        }.into());
        let weak = weak.clone();
        let clock = Rc::downgrade(&timer);
        cancel.set(Some(stop));
        let cancel = cancel.clone();
        timer.start(slint::TimerMode::Repeated, Duration::from_millis(60), move || {
            let Some(w) = weak.upgrade() else { return };
            let settings = w.global::<Settings>();
            let message = if !settings.get_shown() || settings.get_page() != 3
                || !w.window().is_visible() || w.window().is_minimized() || (i < 2 && busy(&w)) {
                t!("Prueba cancelada.").to_owned()
            } else {
                match result.try_recv() {
                    Ok(message) => message,
                    Err(oneshot::error::TryRecvError::Empty) => return,
                    Err(oneshot::error::TryRecvError::Closed) => t!("Falla. La prueba se interrumpió. Reinicia DisCol y reintenta.").to_owned(),
                }
            };
            cancel.take();
            if let Some(timer) = clock.upgrade() { timer.stop(); }
            w.global::<Diagnostics>().set_running(-1);
            rows.set_row_data(i, message.into());
        });
    });
}

async fn run(index: usize) -> String {
    match index {
        0 | 1 => audio_test(index == 0).await.into(),
        2 => discord().await,
        3 => music().await,
        _ => video(index == 4).await.into(),
    }
}

/// Que el motor web esté instalado y que YouTube Music responda. Sin sesión.
async fn music() -> String {
    if !crate::music::available() {
        return t!(
            "Falla. Falta WebView2. Instálalo desde la página de Microsoft y vuelve a probar."
        )
        .into();
    }
    let Ok(http) = crate::tls::client()
        .https_only(true)
        .timeout(Duration::from_secs(6))
        .build()
    else {
        return t!("Falla. No se pudo iniciar la conexión segura.").into();
    };
    crate::guard::contact("https://music.youtube.com", "YouTube Music");
    match http.head("https://music.youtube.com/").send().await {
        Ok(_) => t!("Correcto. YouTube Music responde y el motor web está instalado.").into(),
        Err(_) => t!("Falla. YouTube Music no responde. Revisa la red y vuelve a probar.").into(),
    }
}

fn latency(ms: u128) -> String {
    if ms > 500 {
        tf!(
            "Aviso. Discord respondió en {} ms por HTTPS. Prueba otra red o pausa las descargas.",
            ms
        )
    } else {
        tf!(
            "Bien. Discord respondió en {} ms por HTTPS. La conexión está disponible.",
            ms
        )
    }
}

async fn discord() -> String {
    let Ok(client) = crate::tls::client()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(6))
        .build()
    else {
        return t!("Falla. No se pudo iniciar HTTPS. Reinicia DisCol.").into();
    };
    let start = Instant::now();
    // GET Gateway es público. No usar la sesión ni las cabeceras de la cuenta.
    match client
        .get("https://discord.com/api/v10/gateway")
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => latency(start.elapsed().as_millis()),
        Ok(response) => tf!(
            "Aviso. Discord respondió con HTTP {}. Espera unos minutos y reintenta.",
            response.status().as_u16()
        ),
        Err(_) => {
            t!("Falla. No se pudo conectar con Discord. Revisa la red, el reloj y el cortafuegos.")
                .into()
        }
    }
}

#[cfg(windows)]
async fn video(codec: bool) -> &'static str {
    use tokio::io::AsyncReadExt;
    let args: &[&str] = if codec {
        match crate::video_quality::codec() {
            2 => &["--source", "check-codec", "--codec", "hevc"],
            3 => &["--source", "check-codec", "--codec", "av1"],
            _ => &["--source", "check-codec"],
        }
    } else {
        &["--source", "check-helper"]
    };
    let Ok((_job, mut pipe)) = crate::share::open_helper(args).await else {
        return t!(
            "Falla. No se pudo abrir el auxiliar de vídeo. Reinstala DisCol con su auxiliar original."
        );
    };
    match pipe.read_u8().await {
        Ok(1) if codec => t!(
            "Bien. El códec elegido generó un fotograma clave a 360p. Puedes usarlo en el directo."
        ),
        Ok(1) => t!(
            "Bien. El auxiliar arrancó y respondió por el canal protegido. Está listo para usarse."
        ),
        Ok(0) if codec => t!(
            "Falla. El códec elegido no generó vídeo. Usa H.264 o actualiza el controlador gráfico."
        ),
        _ => t!(
            "Falla. El auxiliar no respondió correctamente. Reinstala la versión incluida con DisCol."
        ),
    }
}

#[cfg(not(windows))]
async fn video(_: bool) -> &'static str {
    t!("Aviso. El auxiliar de vídeo requiere Windows. Prueba en un equipo compatible.")
}

#[derive(Default)]
struct Meter {
    frames: AtomicU32,
    peak: AtomicU32,
    failed: AtomicBool,
}

fn stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    input: bool,
    meter: Arc<Meter>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    f32: FromSample<T>,
{
    let errors = meter.clone();
    let fail = move |_| errors.failed.store(true, Relaxed);
    let channels = usize::from(config.channels.max(1));
    if input {
        device.build_input_stream::<T, _, _>(
            config,
            move |data, _| {
                let peak = data
                    .iter()
                    .map(|&s| f32::from_sample(s).abs())
                    .fold(0.0, f32::max);
                meter.peak.fetch_max(peak.to_bits(), Relaxed);
                meter
                    .frames
                    .fetch_add((data.len() / channels) as u32, Relaxed);
            },
            fail,
            None,
        )
    } else {
        let rate = config.sample_rate as f32;
        let mut frame = 0u32;
        device.build_output_stream::<T, _, _>(
            config,
            move |data, _| {
                for row in data.chunks_exact_mut(channels) {
                    row.fill(T::from_sample(tone(frame as f32 / rate)));
                    frame += 1;
                }
                meter.frames.store(frame, Relaxed);
            },
            fail,
            None,
        )
    }
}

fn tone(t: f32) -> f32 {
    let fade = (t.min(0.5 - t) * 50.).clamp(0., 1.);
    0.075 * fade * (std::f32::consts::TAU * 440. * t).sin()
}

fn open(input: bool, meter: Arc<Meter>) -> Option<(cpal::Stream, u32)> {
    let host = cpal::default_host();
    let (mic, speaker) = audio::chosen_devices();
    let missing = AtomicBool::new(false);
    let device = if input {
        audio::choose_device(
            host.input_devices().ok(),
            mic,
            || host.default_input_device(),
            &missing,
        )?
    } else {
        audio::choose_device(
            host.output_devices().ok(),
            speaker,
            || host.default_output_device(),
            &missing,
        )?
    };
    let format = if input {
        device.default_input_config().ok()?
    } else {
        device.default_output_config().ok()?
    };
    let config = format.config();
    let stream = match format.sample_format() {
        SampleFormat::F32 => stream::<f32>(&device, &config, input, meter),
        SampleFormat::I16 => stream::<i16>(&device, &config, input, meter),
        SampleFormat::U16 => stream::<u16>(&device, &config, input, meter),
        SampleFormat::I32 => stream::<i32>(&device, &config, input, meter),
        _ => return None,
    }
    .ok()?;
    stream.play().ok()?;
    Some((stream, config.sample_rate))
}

async fn audio_test(input: bool) -> &'static str {
    let meter = Arc::new(Meter::default());
    let Some((_stream, rate)) = open(input, meter.clone()) else {
        return if input {
            t!(
                "Falla. No se pudo abrir el micrófono. Revisa el permiso de Windows y la entrada seleccionada."
            )
        } else {
            t!("Falla. No se pudo abrir el altavoz. Conecta el dispositivo o elige otra salida.")
        };
    };
    tokio::time::sleep(Duration::from_millis(if input { 2200 } else { 900 })).await;
    if meter.failed.load(Relaxed) || meter.frames.load(Relaxed) < rate / 2 {
        return t!("Falla. El dispositivo no mantuvo el flujo de audio. Reconéctalo o elige otro.");
    }
    if !input {
        return t!(
            "Bien. La salida recibió el tono. Si no lo oíste, revisa el volumen y el altavoz seleccionado."
        );
    }
    mic_result(f32::from_bits(meter.peak.load(Relaxed)))
}

fn mic_result(peak: f32) -> &'static str {
    if peak < 0.01 {
        t!("Aviso. La señal es muy baja. Habla más cerca o revisa si el micrófono está silenciado.")
    } else if peak >= 0.99 {
        t!("Aviso. La señal alcanza el límite. Baja la ganancia del micrófono en Windows.")
    } else {
        t!("Bien. El micrófono recibe señal sin saturación. Puedes mantener esta entrada.")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_and_network_boundaries() {
        assert_ne!(mic_result(0.), mic_result(0.01));
        assert_ne!(mic_result(0.5), mic_result(0.99));
        assert_eq!(
            latency(500),
            tf!(
                "Bien. Discord respondió en {} ms por HTTPS. La conexión está disponible.",
                500
            )
        );
        assert_eq!(
            latency(501),
            tf!(
                "Aviso. Discord respondió en {} ms por HTTPS. Prueba otra red o pausa las descargas.",
                501
            )
        );
    }

    #[test]
    fn tone_is_soft_and_finite() {
        let samples = (0..48000)
            .map(|n| tone(n as f32 / 48000.))
            .collect::<Vec<_>>();
        assert_eq!(samples[0], 0.);
        assert!(samples.iter().all(|x| x.abs() <= 0.075));
        assert!(samples.iter().any(|x| x.abs() > 0.07));
        assert!(samples[24000..].iter().all(|x| *x == 0.));
    }
}
