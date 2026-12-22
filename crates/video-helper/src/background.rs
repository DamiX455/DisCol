//! Importación local de MP4. Sin audio ni superficies D3D. Cada muestra
//! sale por el pipe privado con su posición en la rejilla de 15 Hz.
use crate::{Result, mf, pipe::Pipe};
use std::{os::windows::io::OwnedHandle, path::Path};
use windows::{Win32::Media::MediaFoundation::*, core::HSTRING};

pub fn run(pipe: Pipe, parent: OwnedHandle) -> Result<()> {
    let mut bytes = [0; 2];
    pipe.read_exact(&parent, &mut bytes);
    let mut name = vec![0; usize::from(u16::from_le_bytes(bytes))];
    pipe.read_exact(&parent, &mut name);
    let name = std::str::from_utf8(&name)?;
    let path = Path::new(name);
    if !path.is_absolute()
        || name.contains('\0')
        || !path.is_file()
        || path.metadata()?.len() > 64 << 20
        || !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err("MP4 inválido".into());
    }
    const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    // SAFETY: MF activo durante toda la importación. Las salidas COM viven
    // hasta el final de la función y solo se selecciona el flujo de vídeo.
    let (reader, w, h, stride) = unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or("faltan atributos")?;
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(name), &attrs)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(STREAM, true)?;
        let size = reader
            .GetNativeMediaType(STREAM, 0)?
            .GetUINT64(&MF_MT_FRAME_SIZE)?;
        let (w, h) = ((size >> 32) as u32, size as u32);
        if w.min(h) < 2 || w.max(h) > 1280 || w * h > 1280 * 720 {
            return Err("resolución de fondo excesiva".into());
        }
        let ty = MFCreateMediaType()?;
        ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(STREAM, None, &ty)?;
        let active = reader.GetCurrentMediaType(STREAM)?;
        if active.GetUINT64(&MF_MT_FRAME_SIZE)? != size
            || active.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_RGB32
        {
            return Err("formato inesperado".into());
        }
        let stride = active
            .GetUINT32(&MF_MT_DEFAULT_STRIDE)
            .unwrap_or((-(w as i32) * 4) as u32) as i32;
        if stride.unsigned_abs() != w * 4 {
            return Err("paso RGB inválido".into());
        }
        (reader, w, h, stride)
    };
    pipe.send(&(w as u16).to_le_bytes())?;
    pipe.send(&(h as u16).to_le_bytes())?;
    let mut rgb = vec![0; (w * h * 3) as usize];
    let (mut start, mut next) = (None, 0);
    for _ in 0..1500 {
        let (mut flags, mut ts, mut sample) = (0, 0, None);
        // SAFETY: lector síncrono, salidas locales, flujo ya negociado.
        unsafe {
            reader.ReadSample(
                STREAM,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )?
        };
        if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0) as u32
            != 0
        {
            return Err("cambio de formato".into());
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
        let Some(sample) = sample else { continue };
        let elapsed = ts.saturating_sub(*start.get_or_insert(ts));
        let slot = elapsed.saturating_mul(15) / 10_000_000;
        if slot >= 180 {
            break;
        }
        if slot < next {
            continue;
        }
        next = slot + 1;
        // SAFETY: la muestra es propietaria de los datos hasta liberar el búfer.
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let width = w as usize;
        let len = (w * h * 4) as usize;
        mf::read_buffer(&buffer, len, |bytes| {
            if bytes.len() != len {
                return Err("RGB incompleto".into());
            }
            for (y, row) in bytes.chunks_exact(width * 4).enumerate() {
                let y = if stride < 0 { h as usize - 1 - y } else { y };
                let out = &mut rgb[y * width * 3..][..width * 3];
                for (dst, src) in out.chunks_exact_mut(3).zip(row.chunks_exact(4)) {
                    dst.copy_from_slice(&[src[2], src[1], src[0]]);
                }
            }
            Ok(())
        })?;
        pipe.send(&(slot as u16).to_le_bytes())?;
        pipe.send(&rgb)?;
    }
    pipe.send(&u16::MAX.to_le_bytes())
}
