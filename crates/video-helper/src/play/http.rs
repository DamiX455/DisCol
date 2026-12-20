//! IStream de solo lectura. El reproductor nunca recibe la URL. Cada cursor
//! conserva como máximo un bloque; un salto pide otro rango, no el archivo.
use std::{ffi::c_void, sync::Mutex};
use windows::{
    Foundation::Uri,
    Storage::Streams::{Buffer, DataReader, IRandomAccessStream, InputStreamOptions},
    Web::Http::{Filters::*, HttpClient, HttpCompletionOption, HttpMethod, HttpRequestMessage},
    Win32::{
        Foundation::*,
        System::{
            Com::*,
            WinRT::{BSOS_DEFAULT, CreateRandomAccessStreamOverStream},
        },
    },
    core::{HRESULT, HSTRING, Ref, Result, implement},
};

const BLOCK: u64 = 256 * 1024;

#[derive(Clone)]
struct Source {
    client: HttpClient,
    uri: Uri,
}
impl Source {
    fn get(&self, offset: u64) -> Result<(u64, Vec<u8>)> {
        let req = HttpRequestMessage::Create(&HttpMethod::Get()?, &self.uri)?;
        let range = format!("bytes={offset}-{}", offset + BLOCK - 1);
        if !req
            .Headers()?
            .TryAppendWithoutValidation(&"Range".into(), &range.into())?
        {
            return Err(E_FAIL.into());
        }
        let res = self
            .client
            .SendRequestWithOptionAsync(&req, HttpCompletionOption::ResponseHeadersRead)?
            .join()?;
        let body = res.Content()?;
        let headers = body.Headers()?;
        let (size, n) = match res.StatusCode()?.0 {
            206 => {
                let r = headers.ContentRange()?;
                let end = r.LastBytePosition()?.Value()?;
                let size = r.Length()?.Value()?;
                if r.FirstBytePosition()?.Value()? != offset
                    || end < offset
                    || end >= size
                    || end - offset >= BLOCK
                {
                    return Err(E_FAIL.into());
                }
                (size, end - offset + 1)
            }
            200 if offset == 0 => {
                let size = headers.ContentLength()?.Value()?;
                (size, size.min(BLOCK))
            }
            _ => return Err(E_FAIL.into()),
        };
        if n == 0 || size > i64::MAX as u64 {
            return Err(E_FAIL.into());
        }
        let input = body.ReadAsInputStreamAsync()?.join()?;
        let buffer = Buffer::Create(n as u32)?;
        let data = input
            .ReadAsync(&buffer, n as u32, InputStreamOptions::None)?
            .join()?;
        let mut bytes = vec![0; n as usize];
        DataReader::FromBuffer(&data)?.ReadBytes(&mut bytes)?;
        Ok((size, bytes))
    }
}
#[derive(Default)]
struct Cursor {
    pos: u64,
    start: u64,
    bytes: Vec<u8>,
}
#[implement(IStream)]
struct Stream {
    src: Source,
    size: u64,
    cursor: Mutex<Cursor>,
}
impl Stream {
    fn read(&self, out: &mut [u8]) -> Result<usize> {
        let mut c = self.cursor.lock().map_err(|_| E_FAIL)?;
        let mut done = 0;
        while done < out.len() && c.pos < self.size {
            if c.pos < c.start || c.pos - c.start >= c.bytes.len() as u64 {
                let (size, bytes) = self.src.get(c.pos)?;
                if size != self.size {
                    return Err(E_FAIL.into());
                }
                c.start = c.pos;
                c.bytes = bytes;
            }
            let data = &c.bytes[(c.pos - c.start) as usize..];
            let n = (out.len() - done).min(data.len());
            out[done..done + n].copy_from_slice(&data[..n]);
            done += n;
            c.pos += n as u64;
        }
        Ok(done)
    }
}
impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, p: *mut c_void, n: u32, used: *mut u32) -> HRESULT {
        if !used.is_null() {
            // SAFETY: contador de salida opcional de ISequentialStream.
            unsafe {
                *used = 0;
            }
        }
        if n == 0 {
            return S_OK;
        }
        if p.is_null() {
            return E_POINTER;
        }
        // SAFETY: el llamante COM proporciona n bytes escribibles.
        let out = unsafe { std::slice::from_raw_parts_mut(p.cast::<u8>(), n as usize) };
        match self.read(out) {
            Ok(len) => {
                if !used.is_null() {
                    // SAFETY: contador no nulo propiedad del llamante.
                    unsafe {
                        *used = len as u32;
                    }
                }
                if len == n as usize { S_OK } else { S_FALSE }
            }
            Err(e) => e.code(),
        }
    }
    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        STG_E_ACCESSDENIED
    }
}
impl IStream_Impl for Stream_Impl {
    fn Seek(&self, delta: i64, origin: STREAM_SEEK, result: *mut u64) -> Result<()> {
        let mut c = self.cursor.lock().map_err(|_| E_FAIL)?;
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => c.pos,
            STREAM_SEEK_END => self.size,
            _ => return Err(E_INVALIDARG.into()),
        };
        c.pos = base.checked_add_signed(delta).ok_or(E_INVALIDARG)?;
        if !result.is_null() {
            // SAFETY: posición de salida opcional no nula de IStream.
            unsafe {
                *result = c.pos;
            }
        }
        Ok(())
    }
    fn Stat(&self, p: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if p.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: COM reserva un STATSTG de salida.
        unsafe {
            p.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size,
                ..Default::default()
            });
        }
        Ok(())
    }
    fn Clone(&self) -> Result<IStream> {
        let pos = self.cursor.lock().map_err(|_| E_FAIL)?.pos;
        Ok(Stream {
            src: self.src.clone(),
            size: self.size,
            cursor: Mutex::new(Cursor {
                pos,
                ..Default::default()
            }),
        }
        .into())
    }
    fn SetSize(&self, _: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
}
pub fn open(url: &str) -> Result<(IRandomAccessStream, HSTRING)> {
    let filter = HttpBaseProtocolFilter::new()?;
    filter.SetAllowAutoRedirect(false)?;
    filter.SetAllowUI(false)?;
    filter.SetCookieUsageBehavior(HttpCookieUsageBehavior::NoCookies)?;
    filter.SetAutomaticDecompression(false)?;
    filter
        .CacheControl()?
        .SetReadBehavior(HttpCacheReadBehavior::NoCache)?;
    filter
        .CacheControl()?
        .SetWriteBehavior(HttpCacheWriteBehavior::NoCache)?;
    let src = Source {
        client: HttpClient::Create(&filter)?,
        uri: Uri::CreateUri(&url.into())?,
    };
    let (size, bytes) = src.get(0)?;
    let mime = if bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        "video/webm"
    } else if matches!(
        bytes.get(4..8),
        Some(b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free")
    ) {
        "video/mp4"
    } else {
        return Err(E_FAIL.into());
    };
    let stream: IStream = Stream {
        src,
        size,
        cursor: Mutex::new(Cursor {
            bytes,
            ..Default::default()
        }),
    }
    .into();
    // SAFETY: IStream válido, la envoltura WinRT conserva su propia referencia.
    let view = unsafe { CreateRandomAccessStreamOverStream(&stream, BSOS_DEFAULT)? };
    Ok((view, mime.into()))
}
