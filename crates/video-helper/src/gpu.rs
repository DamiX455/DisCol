//! El fotograma WGC no sale del callback. Solo circulan superficies NV12 propias.
use crate::{Result, scale::scale_to};
use std::{mem::ManuallyDrop, sync::Arc};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{Direct3D11::*, Dxgi::Common::*},
        Media::MediaFoundation::*,
    },
    core::Interface,
};

pub struct Surface {
    texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
    pub device: ID3D11Device,
    pub size: (usize, usize),
}

impl Surface {
    pub fn buffer(&self) -> Result<IMFMediaBuffer> {
        // SAFETY: textura NV12 con un solo subrecurso, propiedad de esta superficie.
        let buf =
            unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &self.texture, 0, false)? };
        let (w, h) = self.size;
        // SAFETY: longitud compacta de los dos planos NV12 de dimensiones pares.
        unsafe { buf.SetCurrentLength((w * h * 3 / 2) as u32)? };
        Ok(buf)
    }

    // Codificadores que reciben NV12 en memoria en vez de una superficie DXGI.
    pub fn download(&self, bytes: &mut Vec<u8>) -> Result<()> {
        let planar: IMF2DBuffer = self.buffer()?.cast()?;
        let (w, h) = self.size;
        bytes.resize(w * h * 3 / 2, 0);
        // SAFETY: el destino cubre los dos planos contiguos de esta textura NV12.
        unsafe { planar.ContiguousCopyTo(bytes)? };
        Ok(())
    }
}

pub struct Processor {
    device: ID3D11Device,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    formats: ID3D11VideoProcessorEnumerator,
    pub input: (u32, u32),
    source_rect: (u32, u32),
    size: (usize, usize),
    pool: Vec<Arc<Surface>>,
}

impl Processor {
    pub fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        input: (u32, u32),
        fps: u32,
        max: (u32, u32),
    ) -> Result<Self> {
        let video: ID3D11VideoDevice = device.cast()?;
        let context: ID3D11VideoContext = context.cast()?;
        let size = scale_to(input.0, input.1, max).ok_or("tamaño WGC inválido")?;
        let rate = DXGI_RATIONAL {
            Numerator: fps,
            Denominator: 1,
        };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: size.0 as u32,
            OutputHeight: size.1 as u32,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: descriptor inicializado para las dimensiones de entrada y salida reales.
        let formats = unsafe { video.CreateVideoProcessorEnumerator(&desc)? };
        // SAFETY: enumerador del mismo dispositivo, primer modo de conversión.
        let processor = unsafe { video.CreateVideoProcessor(&formats, 0)? };
        let dst = RECT {
            right: desc.OutputWidth as i32,
            bottom: desc.OutputHeight as i32,
            ..Default::default()
        };
        // SAFETY: flujo cero progresivo y contexto del mismo dispositivo que el procesador.
        unsafe { context.VideoProcessorSetStreamFrameFormat(&processor, 0, desc.InputFrameFormat) };
        // SAFETY: dst está dentro de la vista de salida y solo se lee durante la llamada.
        unsafe { context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst)) };
        // SAFETY: se desactivan los filtros opcionales del único flujo.
        unsafe { context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false) };
        Ok(Self {
            device: device.clone(),
            video,
            context,
            processor,
            formats,
            input,
            source_rect: input,
            size,
            pool: Vec::new(),
        })
    }

    fn surface(&self) -> Result<Surface> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.size.0 as u32,
            Height: self.size.1 as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: textura sin datos iniciales y salida COM válida, se llena antes de publicarla.
        unsafe {
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?
        };
        let texture = texture.ok_or("no se creó la textura NV12")?;
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        // SAFETY: vista del mip cero de la textura del mismo dispositivo y enumerador.
        unsafe {
            self.video.CreateVideoProcessorOutputView(
                &texture,
                &self.formats,
                &desc,
                Some(&mut view),
            )?
        };
        Ok(Surface {
            texture,
            view: view.ok_or("sin vista NV12")?,
            device: self.device.clone(),
            size: self.size,
        })
    }

    #[cfg(test)]
    pub fn allocated_surfaces(&self) -> usize {
        self.pool.len()
    }

    pub fn convert(
        &mut self,
        texture: &ID3D11Texture2D,
        input: (u32, u32),
    ) -> Result<Option<Arc<Surface>>> {
        // Solo este productor puede volver a prestar una superficie sin lectores.
        // Límite de ocho muestras pendientes, más la actual y la del intercambio.
        let index = match self.pool.iter_mut().position(|s| Arc::get_mut(s).is_some()) {
            Some(i) => i,
            None if self.pool.len() >= 10 => return Ok(None),
            None => {
                self.pool.push(Arc::new(self.surface()?));
                self.pool.len() - 1
            }
        };
        let dst = &self.pool[index];
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        // SAFETY: la textura BGRA del dispositivo sigue viva hasta terminar el blit.
        unsafe {
            self.video.CreateVideoProcessorInputView(
                texture,
                &self.formats,
                &desc,
                Some(&mut view),
            )?
        };
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(view.ok_or("sin vista BGRA")?)),
            ..Default::default()
        };
        // Durante el arrastre solo cambia la región de entrada. El destino
        // sigue siendo el NV12 del codificador hasta confirmar el nuevo tamaño.
        if self.source_rect != input {
            let src = RECT {
                right: input.0 as i32,
                bottom: input.1 as i32,
                ..Default::default()
            };
            // SAFETY: src abarca exactamente la textura BGRA prestada de este flujo.
            unsafe {
                self.context
                    .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&src))
            };
            self.source_rect = input;
        }
        // SAFETY: ambas vistas viven durante el blit y no hay fotogramas pasados ni futuros.
        let blit = unsafe {
            self.context.VideoProcessorBlt(
                &self.processor,
                &dst.view,
                0,
                std::slice::from_ref(&stream),
            )
        };
        // SAFETY: liberamos la única referencia de entrada del descriptor exactamente una vez.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        blit?;
        Ok(Some(dst.clone()))
    }
}
