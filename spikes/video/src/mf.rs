//! Decodificador H.264 por software de Media Foundation (MFT síncrono
//! CLSID_CMSH264DecoderMFT, msmpeg2vdec.dll), sin gestor D3D: todo en CPU.

use crate::{Frame, Plane};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{GUID, Result};

/// {62CE7E72-4C71-4D20-B15D-452831A87D9D}, declarado en wmcodecdsp.h.
const CLSID_CMSH264_DECODER_MFT: GUID = GUID::from_u128(0x62ce7e72_4c71_4d20_b15d_452831a87d9d);

pub struct Decoder {
    mft: IMFTransform,
    width: usize,
    height: usize,
    stride: usize,
    out_size: u32,
    provides: bool,
    out: Option<IMFSample>,
    ts: i64,
}

impl Decoder {
    pub fn new() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
            let mft: IMFTransform = CoCreateInstance(&CLSID_CMSH264_DECODER_MFT, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(attrs) = mft.GetAttributes() {
                // Baja latencia: un fotograma de entrada produce uno de salida.
                attrs.SetUINT32(&CODECAPI_AVLowLatencyMode, 1)?;
                if let Some(n) = std::env::var("SPIKE_MF_HILOS").ok().and_then(|v| v.parse().ok()) {
                    attrs.SetUINT32(&CODECAPI_AVDecNumWorkerThreads, n)?;
                }
            }
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            mft.SetInputType(0, &input, 0)?;
            let mut d = Self { mft, width: 0, height: 0, stride: 0, out_size: 0, provides: false, out: None, ts: 0 };
            d.select_output()?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    unsafe fn select_output(&mut self) -> Result<()> {
        unsafe {
            let mut i = 0;
            loop {
                let t = self.mft.GetOutputAvailableType(0, i)?;
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_I420 {
                    self.mft.SetOutputType(0, &t, 0)?;
                    break;
                }
                i += 1;
            }
            let t = self.mft.GetOutputCurrentType(0)?;
            let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
            self.width = (size >> 32) as usize;
            self.height = (size & 0xffff_ffff) as usize;
            self.stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32 as usize).unwrap_or(self.width);
            let info = self.mft.GetOutputStreamInfo(0)?;
            self.out_size = info.cbSize;
            self.provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            self.out = None;
            Ok(())
        }
    }

    /// Entrega una access unit completa y llama a `sink` por cada fotograma.
    pub fn decode(&mut self, au: &[u8], mut sink: impl FnMut(Frame<'_>)) -> Result<()> {
        unsafe {
            let buf = MFCreateMemoryBuffer(au.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
            buf.Unlock()?;
            buf.SetCurrentLength(au.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(self.ts)?;
            sample.SetSampleDuration(333_333)?;
            self.ts += 333_333;
            loop {
                match self.mft.ProcessInput(0, &sample, 0) {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => self.drain(&mut sink)?,
                    Err(e) => return Err(e),
                }
            }
            self.drain(&mut sink)
        }
    }

    unsafe fn drain(&mut self, sink: &mut impl FnMut(Frame<'_>)) -> Result<()> {
        unsafe {
            loop {
                if !self.provides && self.out.is_none() {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                    self.out = Some(s);
                }
                let mut db = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(self.out.clone()),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0;
                let r = self.mft.ProcessOutput(0, &mut db, &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut db[0].pSample);
                drop(std::mem::ManuallyDrop::take(&mut db[0].pEvents));
                match r {
                    Ok(()) => {
                        let Some(sample) = sample else { continue };
                        let buf = sample.ConvertToContiguousBuffer()?;
                        let mut p = std::ptr::null_mut();
                        let mut len = 0u32;
                        buf.Lock(&mut p, None, Some(&mut len))?;
                        let data = std::slice::from_raw_parts(p, len as usize);
                        let (w, h, s) = (self.width, self.height, self.stride);
                        let y_len = s * h;
                        let c_len = (s / 2) * (h / 2);
                        if data.len() >= y_len + 2 * c_len {
                            sink(Frame {
                                width: w,
                                height: h,
                                y: Plane { data: &data[..y_len], stride: s },
                                u: Plane { data: &data[y_len..y_len + c_len], stride: s / 2 },
                                v: Plane { data: &data[y_len + c_len..y_len + 2 * c_len], stride: s / 2 },
                            });
                        }
                        buf.Unlock()?;
                        if !self.provides {
                            // Reutilizar el mismo búfer de salida.
                            buf.SetCurrentLength(0)?;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.select_output()?,
                    Err(e) => return Err(e),
                }
            }
        }
    }
}
