//! AEC del sistema para la captura real de llamadas. La mera presencia del
//! control de referencia no implica que se esté aplicando el efecto.
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait};
use rtrb::{Producer, RingBuffer};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{GUID, HSTRING};

use super::{Capture, NATIVE_ECHO, Ordering, chosen_devices, ring_len};

// KSMedia.h, AUDIO_EFFECT_TYPE_ACOUSTIC_ECHO_CANCELLATION.
const AEC: GUID = GUID::from_u128(0x6f64adbe_8211_11e2_8c70_2c27d7f001fa);

struct Com;
impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: corresponde al CoInitializeEx de este mismo hilo.
        unsafe { CoUninitialize() }
    }
}

pub(super) struct Input {
    capture: IAudioCaptureClient,
    effects: IAudioEffectsManager,
    client: IAudioClient2,
    ring: Producer<f32>,
    checked: Instant,
    _com: Com,
}

fn aec_on(effects: &[AUDIO_EFFECT]) -> bool {
    effects.iter().any(|e| e.id == AEC && e.state.0 == 1) // AUDIO_EFFECT_STATE_ON
}

fn active(manager: &IAudioEffectsManager) -> bool {
    let mut effects = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: GetAudioEffects entrega count entradas y transfiere la
    // propiedad de la matriz. No se conserva ninguna referencia al salir.
    unsafe {
        if manager.GetAudioEffects(&mut effects, &mut count).is_err() || effects.is_null() {
            return false;
        }
        let on = aec_on(std::slice::from_raw_parts(effects, count as usize));
        CoTaskMemFree(Some(effects.cast()));
        on
    }
}

impl Input {
    pub(super) fn open(host: &cpal::Host) -> Option<(Self, Capture)> {
        let (mic, speakers) = chosen_devices();
        let endpoint = |choice: Option<super::Choice>, input: bool| {
            let id = match choice {
                Some(c) => c.id.parse::<cpal::DeviceId>().ok()?,
                None if input => host.default_input_device()?.id().ok()?,
                None => host.default_output_device()?.id().ok()?,
            };
            Some(HSTRING::from(id.1.as_str()))
        };
        // SAFETY: dueño único por hilo, formato PCM mono de 16 bits. Los
        // identificadores y estructuras viven durante las llamadas COM.
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ok()?;
            let com = Com;
            let input = endpoint(mic, true)?;
            let custom = speakers.is_some();
            let output = endpoint(speakers, false)?;
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = devices.GetDevice(&input).ok()?;
            // Un identificador editado nunca debe convertir una salida en entrada.
            use windows::core::Interface;
            if device.cast::<IMMEndpoint>().ok()?.GetDataFlow().ok()? != eCapture {
                return None;
            }
            let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None).ok()?;
            client
                .SetClientProperties(&AudioClientProperties {
                    cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
                    eCategory: AudioCategory_Communications,
                    ..Default::default()
                })
                .ok()?;
            let format = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: 1,
                nSamplesPerSec: 48000,
                nAvgBytesPerSec: 96000,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                    600_000,
                    0,
                    &format,
                    None,
                )
                .ok()?;
            match client.GetService::<IAcousticEchoCancellationControl>() {
                Ok(control) => control.SetEchoCancellationRenderEndpoint(&output).ok()?,
                Err(_) if custom => return None,
                Err(_) => {}
            }
            let effects: IAudioEffectsManager = client.GetService().ok()?;
            let capture: IAudioCaptureClient = client.GetService().ok()?;
            if !active(&effects) {
                return None;
            }
            let (producer, ring) = RingBuffer::new(ring_len(48000, 1));
            client.Start().ok()?;
            let stream = Self {
                capture,
                effects,
                client,
                ring: producer,
                checked: Instant::now(),
                _com: com,
            };
            if !active(&stream.effects) {
                return None;
            }
            NATIVE_ECHO.store(true, Ordering::Relaxed);
            Some((
                stream,
                Capture {
                    ring,
                    rate: 48000,
                    channels: 1,
                },
            ))
        }
    }

    pub(super) fn read(&mut self) -> windows::core::Result<()> {
        if self.checked.elapsed() >= Duration::from_secs(1) {
            NATIVE_ECHO.store(active(&self.effects), Ordering::Relaxed);
            self.checked = Instant::now();
        }
        // SAFETY: PCM mono de formato fijo, válido entre GetBuffer y
        // ReleaseBuffer. Un paquete silencioso puede carecer de dirección.
        unsafe {
            for _ in 0..16 {
                if self.capture.GetNextPacketSize()? == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                if frames == 0 {
                    break;
                }
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                for n in 0..self.ring.slots().min(frames as usize) {
                    let sample = if silent {
                        0.0
                    } else {
                        f32::from(data.cast::<i16>().add(n).read_unaligned()) / 32768.0
                    };
                    let _ = self.ring.push(sample);
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
        Ok(())
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        NATIVE_ECHO.store(false, Ordering::Relaxed);
        // SAFETY: cliente iniciado en este hilo, aún conserva su contexto COM.
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(test)]
#[test]
fn native_requires_the_exact_effect_and_on_state() {
    let mut effect = AUDIO_EFFECT {
        state: AUDIO_EFFECT_STATE(1),
        ..Default::default()
    };
    assert!(!aec_on(&[effect]));
    effect.id = AEC;
    effect.state = AUDIO_EFFECT_STATE(0);
    assert!(!aec_on(&[effect]));
    effect.state = AUDIO_EFFECT_STATE(1);
    assert!(aec_on(&[effect]));
}
