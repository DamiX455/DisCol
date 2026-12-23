//! El altavoz: WASAPI en modo compartido, así que suena junto a las llamadas
//! de DisCol y a lo demás. Se rellena por tiempo, no por avisos: con 100 ms
//! de búfer bastan unos 30 despertares por segundo.

use std::time::{Duration, Instant};

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::{PWSTR, w};

use crate::output::Mode;

/// En unidades de 100 ns.
const BUFFER: i64 = 1_000_000;

/// COM en este hilo mientras exista.
struct Com;

impl Com {
    fn start() -> Result<Self, ()> {
        // SAFETY: cada éxito se empareja con el CoUninitialize del Drop, en
        // el mismo hilo: `Com` no sale de él.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(drop)?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: corresponde al CoInitializeEx de `start`.
        unsafe { CoUninitialize() }
    }
}

pub struct Speaker {
    pub rate: u32,
    device: Option<Device>,
    /// Lo que le quedaba por sonar la última vez que se supo, y cuándo.
    inside: (Instant, usize),
    /// Reloj sin dispositivo: muestras ya entregadas desde el principio.
    clock: (Instant, u64),
}

// Los campos se sueltan en orden: los objetos COM antes que COM.
struct Device {
    render: IAudioRenderClient,
    client: IAudioClient,
    size: u32,
    started: bool,
    muted: bool,
    /// Si sigue a la salida predeterminada: su nombre interno y cuándo se miró.
    follow: Option<(IMMDeviceEnumerator, String, Instant)>,
    /// Prioridad de sonido del hilo.
    task: HANDLE,
    _com: Com,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: cliente y asa propios, abiertos en este hilo.
        unsafe {
            let _ = self.client.Stop();
            if !self.task.is_invalid() {
                let _ = AvRevertMmThreadCharacteristics(self.task);
            }
        }
    }
}

impl Speaker {
    /// Cada cuánto se rellena.
    pub const PERIOD: Duration = Duration::from_millis(30);

    pub fn open(mode: Mode, name: Option<&str>) -> Result<Self, ()> {
        let clock = (Instant::now(), 0);
        // Las pruebas también desenchufan los altavoces.
        #[cfg(test)]
        if name == Some("roto") {
            return Err(());
        }
        if mode == Mode::Null {
            return Ok(Self {
                rate: 48_000,
                device: None,
                inside: (Instant::now(), 0),
                clock,
            });
        }
        let (device, rate) = Device::open(mode == Mode::Muted, name)?;
        Ok(Self {
            rate,
            device: Some(device),
            inside: (Instant::now(), 0),
            clock,
        })
    }

    pub fn latency_ms(&self) -> u32 {
        if self.device.is_some() {
            (BUFFER / 10_000) as u32
        } else {
            0
        }
    }

    /// Muestras que caben ahora. `Err` si el dispositivo ya no vale.
    pub fn room(&mut self) -> Result<usize, ()> {
        match &mut self.device {
            Some(device) => {
                let free = device.room()?;
                self.inside = (Instant::now(), device.size as usize - free);
                Ok(free)
            }
            None => {
                let due = (self.clock.0.elapsed().as_secs_f64() * f64::from(self.rate)) as u64;
                Ok(due
                    .saturating_sub(self.clock.1)
                    .min(u64::from(self.rate) / 10) as usize)
            }
        }
    }

    pub fn write(&mut self, mix: &[f32]) -> Result<(), ()> {
        self.clock.1 += mix.len() as u64 / 2;
        match &mut self.device {
            Some(device) => {
                device.write(mix)?;
                self.inside.1 += mix.len() / 2;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Hay un dispositivo de verdad.
    pub fn real(&self) -> bool {
        self.device.is_some()
    }

    /// Muestras entregadas que aún no han sonado.
    pub fn pending(&self) -> usize {
        let Some(device) = &self.device else { return 0 };
        // SAFETY: cliente propio e inicializado.
        match unsafe { device.client.GetCurrentPadding() } {
            Ok(frames) => frames as usize,
            // Ya desenchufado: por el reloj.
            Err(_) => {
                let gone = self.inside.0.elapsed().as_secs_f64() * f64::from(self.rate);
                self.inside.1.saturating_sub(gone as usize)
            }
        }
    }
}

impl Device {
    fn open(muted: bool, name: Option<&str>) -> Result<(Self, u32), ()> {
        let com = Com::start()?;
        // SAFETY: llamadas COM con punteros válidos durante cada llamada; el
        // formato que devuelve GetMixFormat se copia y se libera aquí.
        unsafe {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(drop)?;
            // Si la elegida no está, la predeterminada: mejor que callar.
            let chosen = name.and_then(|name| find(&devices, name));
            let following = chosen.is_none();
            let device = match chosen {
                Some(device) => device,
                None => devices
                    .GetDefaultAudioEndpoint(eRender, eMultimedia)
                    .map_err(drop)?,
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(drop)?;
            let native = client.GetMixFormat().map_err(drop)?;
            let rate = (*native).nSamplesPerSec;
            CoTaskMemFree(Some(native.cast()));
            // Más de 96 kHz no aporta nada y cuesta el doble.
            let rate = if (22_050..=96_000).contains(&rate) {
                rate
            } else {
                48_000
            };
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: 2,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    BUFFER,
                    0,
                    &format,
                    None,
                )
                .map_err(drop)?;
            let size = client.GetBufferSize().map_err(drop)?;
            let render: IAudioRenderClient = client.GetService().map_err(drop)?;
            // El nombre que se ve en el mezclador de volumen de Windows.
            if let Ok(session) = client.GetService::<IAudioSessionControl>() {
                let _ = session.SetDisplayName(w!("DisCol · LilyMusic"), std::ptr::null());
            }
            let mut index = 0;
            let task = AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index).unwrap_or_default();
            let follow = match (following, id(&device)) {
                (true, Some(id)) => Some((devices, id, Instant::now())),
                _ => None,
            };
            let this = Self {
                render,
                client,
                size,
                started: false,
                muted,
                follow,
                task,
                _com: com,
            };
            Ok((this, rate))
        }
    }

    fn room(&mut self) -> Result<usize, ()> {
        // El usuario enchufó unos cascos: se pasa a la nueva predeterminada.
        if let Some((devices, id, seen)) = &mut self.follow
            && seen.elapsed() > Duration::from_secs(2)
        {
            *seen = Instant::now();
            // SAFETY: enumerador propio de este hilo.
            let now = unsafe { devices.GetDefaultAudioEndpoint(eRender, eMultimedia) };
            if now
                .ok()
                .and_then(|d| self::id(&d))
                .is_some_and(|now| now != *id)
            {
                return Err(());
            }
        }
        // SAFETY: cliente propio e inicializado.
        let used = unsafe { self.client.GetCurrentPadding() }.map_err(drop)?;
        Ok(self.size.saturating_sub(used) as usize)
    }

    fn write(&mut self, mix: &[f32]) -> Result<(), ()> {
        let frames = (mix.len() / 2) as u32;
        // SAFETY: GetBuffer da sitio para `frames` muestras de dos f32, que es
        // justo lo que mide `mix`, y se devuelve antes de salir.
        unsafe {
            let data = self.render.GetBuffer(frames).map_err(drop)?;
            let flags = if self.muted {
                AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
            } else {
                std::ptr::copy_nonoverlapping(mix.as_ptr(), data.cast::<f32>(), mix.len());
                0
            };
            self.render.ReleaseBuffer(frames, flags).map_err(drop)?;
            if !self.started {
                self.client.Start().map_err(drop)?;
                self.started = true;
            }
        }
        Ok(())
    }
}

/// Copia y libera un texto que Windows entregó.
fn text(value: PWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: texto terminado en cero, reservado con CoTaskMemAlloc y nuestro.
    unsafe {
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0.cast()));
        text
    }
}

fn id(device: &IMMDevice) -> Option<String> {
    // SAFETY: objeto vivo; el texto pasa a ser nuestro.
    text(unsafe { device.GetId() }.ok()?)
}

fn name(device: &IMMDevice) -> Option<String> {
    // SAFETY: objetos vivos; PROPVARIANT se libera solo al soltarse.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        text(PropVariantToStringAlloc(&value).ok()?)
    }
}

fn all(devices: &IMMDeviceEnumerator) -> Vec<IMMDevice> {
    // SAFETY: enumerador vivo; los índices van de 0 a la cuenta.
    unsafe {
        let Ok(list) = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let count = list.GetCount().unwrap_or(0);
        (0..count).filter_map(|i| list.Item(i).ok()).collect()
    }
}

fn find(devices: &IMMDeviceEnumerator, wanted: &str) -> Option<IMMDevice> {
    all(devices)
        .into_iter()
        .find(|d| name(d).as_deref() == Some(wanted))
}

/// Nombres de las salidas conectadas.
pub fn names() -> Vec<String> {
    let Ok(_com) = Com::start() else {
        return Vec::new();
    };
    // SAFETY: COM está iniciado en este hilo hasta el final de la función.
    let devices: windows::core::Result<IMMDeviceEnumerator> =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) };
    let Ok(devices) = devices else {
        return Vec::new();
    };
    all(&devices).iter().filter_map(name).collect()
}

/// Memoria privada del proceso, en KB: comprometida y en RAM.
pub fn memory() -> (u32, u32) {
    use windows::Win32::System::ProcessStatus::*;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut info = PROCESS_MEMORY_COUNTERS_EX2 {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32,
        ..Default::default()
    };
    // SAFETY: la estructura es nuestra y `cb` dice su tamaño de verdad.
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut info).cast(), info.cb) };
    if ok.is_err() {
        return (0, 0);
    }
    (
        (info.PrivateUsage / 1024) as u32,
        (info.PrivateWorkingSetSize / 1024) as u32,
    )
}

/// Tope de memoria del propio motor: si un archivo hostil la dispara, cae
/// este proceso y no el equipo. La app lo vuelve a abrir.
pub fn cap_memory(bytes: usize) {
    use windows::Win32::System::JobObjects::*;
    use windows::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: trabajo propio sin nombre; el asa se deja abierta a propósito
    // hasta que termine el proceso.
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else {
            return;
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = bytes;
        let size = size_of_val(&limits) as u32;
        let info = (&raw const limits).cast();
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, info, size).is_ok() {
            let _ = AssignProcessToJobObject(job, GetCurrentProcess());
        }
    }
}
