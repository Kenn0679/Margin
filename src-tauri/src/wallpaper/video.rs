use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::Duration;

use windows::core::{Error, Interface, Result, GUID, PCWSTR, PROPVARIANT};
use windows::Win32::Foundation::{BOOL, E_FAIL, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;
use windows::Win32::Graphics::Dxgi::DXGI_SWAP_CHAIN_DESC1;
use windows::Win32::Media::MediaFoundation::*;

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const READER_ERROR: u32 = MF_SOURCE_READERF_ERROR.0 as u32;
const END: u32 = MF_SOURCE_READERF_ENDOFSTREAM.0 as u32;
const TYPE_CHANGED: u32 = (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0
    | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32;

struct Foundation;
impl Drop for Foundation {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// Decode a single video frame on the Settings worker. Only the small preview leaves the worker.
pub(super) fn preview(path: &Path) -> Result<crate::ui::surface::ImageData> {
    let path = std::path::absolute(path).map_err(|error| Error::new(E_FAIL, error.to_string()))?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
        let _foundation = Foundation;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or(E_FAIL)?;
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attributes)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(STREAM, true)?;
        let format = MFCreateMediaType()?;
        format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(STREAM, None, &format)?;
        for _ in 0..16 {
            let mut flags = 0;
            let mut sample = None;
            reader.ReadSample(STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & READER_ERROR != 0 { break; }
            if let Some(sample) = sample {
                let format = reader.GetCurrentMediaType(STREAM)?;
                let size = format.GetUINT64(&MF_MT_FRAME_SIZE)?;
                let (width, height) = ((size >> 32) as u32, size as u32);
                if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 34_000_000 {
                    return Err(Error::from(E_FAIL));
                }
                let stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|stride| stride as i32)
                    .unwrap_or(MFGetStrideForBitmapInfoHeader(MFVideoFormat_RGB32.data1, width)?);
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut start = std::ptr::null_mut();
                let mut length = 0;
                buffer.Lock(&mut start, None, Some(&mut length))?;
                let result = if start.is_null() {
                    Err(Error::from(E_FAIL))
                } else {
                    thumbnail(std::slice::from_raw_parts(start, length as usize), width, height, stride)
                };
                let _ = buffer.Unlock();
                return result;
            }
            if flags & END != 0 { break; }
        }
    }
    Err(Error::from(E_FAIL))
}

fn thumbnail(bytes: &[u8], width: u32, height: u32, stride: i32) -> Result<crate::ui::surface::ImageData> {
    let pitch = stride.unsigned_abs() as usize;
    let row_bytes = width as usize * 4;
    if pitch < row_bytes || pitch * (height as usize - 1) + row_bytes > bytes.len() {
        return Err(Error::from(E_FAIL));
    }
    let scale = (640.0 / f64::from(width)).min(360.0 / f64::from(height)).min(1.0);
    let (w, h) = (((f64::from(width) * scale) as u32).max(1), ((f64::from(height) * scale) as u32).max(1));
    let mut pbgra = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let y = y * height / h;
        let line = (if stride < 0 { height - 1 - y } else { y }) as usize * pitch;
        for x in 0..w {
            let offset = line + (x * width / w) as usize * 4;
            pbgra.extend_from_slice(&bytes[offset..offset + 3]);
            pbgra.push(255);
        }
    }
    Ok(crate::ui::surface::ImageData { width: w, height: h, pbgra })
}

pub(super) struct Video {
    reader: IMFSourceReader,
    pipeline: Pipeline,
    _manager: IMFDXGIDeviceManager,
    _foundation: Foundation,
    pending: Option<(i64, IMFSample)>,
    zero: Option<i64>,
    loop_at: i64,
    end_of_file: bool,
}

impl Video {
    pub(super) fn new(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        output: ID3D11Texture2D,
        size: DXGI_SWAP_CHAIN_DESC1,
        path: &str,
    ) -> Result<Self> {
        let path = Path::new(path);
        if !crate::config::wallpaper_video_extension(path) || !path.is_file() {
            return Err(Error::new(
                E_FAIL,
                "Wallpaper video is missing or has an unsupported extension",
            ));
        }
        let multithread: ID3D11Multithread = context.cast()?;
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
        }
        let foundation = Foundation;
        let (mut token, mut manager, mut attrs) = (0, None, None);
        unsafe {
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            MFCreateAttributes(&mut attrs, 3)?;
        }
        let manager = manager.ok_or(E_FAIL)?;
        let attrs = attrs.ok_or(E_FAIL)?;
        // Avoid CPU-readable frames. The source reader hands the video processor its decoder surface.
        unsafe {
            manager.ResetDevice(device, token)?;
            attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            attrs.SetUINT32(&MF_SOURCE_READER_DISABLE_DXVA, 0)?;
        }
        let path = std::path::absolute(path).map_err(|err| Error::new(E_FAIL, err.to_string()))?;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(wide.as_ptr()), &attrs)? };
        unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            reader.SetCurrentMediaType(STREAM, None, &format)?;
        }
        let video_device = device.cast()?;
        let video_context = context.cast()?;
        let pipeline = Pipeline::new(video_device, video_context, output, size, &reader)?;
        Ok(Self {
            reader,
            pipeline,
            _manager: manager,
            _foundation: foundation,
            pending: None,
            zero: None,
            loop_at: 0,
            end_of_file: false,
        })
    }

    pub(super) fn draw(&mut self, elapsed: Duration) -> Result<bool> {
        let elapsed = (elapsed.as_nanos() / 100).min(i64::MAX as u128) as i64;
        let mut frame = None;
        // Consume due timestamps so a 60 fps source preserves its speed at a 30 fps cap.
        for _ in 0..12 {
            if let Some((time, _)) = &self.pending {
                if *time > elapsed.saturating_sub(self.loop_at) {
                    break;
                }
                frame = self.pending.take().map(|(_, sample)| sample);
            }
            if self.end_of_file {
                if frame.is_none() {
                    unsafe {
                        self.reader
                            .SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(0_i64))?
                    };
                    self.zero = None;
                    self.loop_at = elapsed;
                    self.end_of_file = false;
                } else {
                    break;
                }
            }

            let (mut flags, mut stamp, mut sample) = (0, 0, None);
            unsafe {
                self.reader.ReadSample(
                    STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut stamp),
                    Some(&mut sample),
                )?
            };
            if flags & READER_ERROR != 0 {
                return Err(Error::new(
                    E_FAIL,
                    "Media Foundation could not decode the wallpaper video",
                ));
            }
            if flags & TYPE_CHANGED != 0 {
                self.pipeline.reconfigure(&self.reader)?;
                frame = None;
            }
            if let Some(sample) = sample {
                let zero = *self.zero.get_or_insert(stamp);
                self.pending = Some((stamp.saturating_sub(zero), sample));
            }
            self.end_of_file = flags & END != 0;
            if self.end_of_file && self.zero.is_none() {
                return Err(Error::new(E_FAIL, "No decodable video frames in wallpaper"));
            }
        }
        if let Some(frame) = frame {
            self.pipeline.draw(&frame)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

struct Pipeline {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    output: ID3D11Texture2D,
    size: DXGI_SWAP_CHAIN_DESC1,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    view: ID3D11VideoProcessorOutputView,
}

impl Pipeline {
    fn new(
        device: ID3D11VideoDevice,
        context: ID3D11VideoContext,
        output: ID3D11Texture2D,
        size: DXGI_SWAP_CHAIN_DESC1,
        reader: &IMFSourceReader,
    ) -> Result<Self> {
        let format = unsafe { reader.GetCurrentMediaType(STREAM)? };
        let dimensions = unsafe { format.GetUINT64(&MF_MT_FRAME_SIZE)? };
        let (width, height) = ((dimensions >> 32) as u32, dimensions as u32);
        if width == 0 || height == 0 {
            return Err(Error::new(E_FAIL, "Wallpaper video has invalid dimensions"));
        }
        let frame_rate =
            unsafe { format.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or((30_u64 << 32) | 1);
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL {
                Numerator: (frame_rate >> 32) as u32,
                Denominator: (frame_rate as u32).max(1),
            },
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: DXGI_RATIONAL {
                Numerator: 60,
                Denominator: 1,
            },
            OutputWidth: size.Width,
            OutputHeight: size.Height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = unsafe { device.CreateVideoProcessorEnumerator(&desc)? };
        let processor = unsafe { device.CreateVideoProcessor(&enumerator, 0)? };
        let mut view = None;
        unsafe {
            device.CreateVideoProcessorOutputView(
                &output,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                },
                Some(&mut view),
            )?;
            let destination = RECT {
                left: 0,
                top: 0,
                right: size.Width as i32,
                bottom: size.Height as i32,
            };
            let source = crop(width, height, size.Width, size.Height);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&destination));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&destination));
            context.VideoProcessorSetOutputAlphaFillMode(
                &processor,
                D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                0,
            );
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        }
        Ok(Self {
            device,
            context,
            output,
            size,
            enumerator,
            processor,
            view: view.ok_or(E_FAIL)?,
        })
    }

    fn reconfigure(&mut self, reader: &IMFSourceReader) -> Result<()> {
        *self = Self::new(
            self.device.clone(),
            self.context.clone(),
            self.output.clone(),
            self.size,
            reader,
        )?;
        Ok(())
    }

    fn draw(&self, sample: &IMFSample) -> Result<()> {
        let buffer = unsafe { sample.GetBufferByIndex(0)? };
        let dxgi: IMFDXGIBuffer = buffer.cast().map_err(|_| {
            Error::new(
                E_FAIL,
                "The selected video decoder did not produce a hardware texture",
            )
        })?;
        let mut texture = std::ptr::null_mut();
        unsafe { dxgi.GetResource(&ID3D11Texture2D::IID, &mut texture)? };
        if texture.is_null() {
            return Err(E_FAIL.into());
        }
        let texture = unsafe { ID3D11Texture2D::from_raw(texture) };
        let subresource = unsafe { dxgi.GetSubresourceIndex()? };
        let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut texture_desc) };
        let mip_count = texture_desc.MipLevels.max(1);
        let mut input = None;
        unsafe {
            self.device.CreateVideoProcessorInputView(
                &texture,
                &self.enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: subresource % mip_count,
                            ArraySlice: subresource / mip_count,
                        },
                    },
                },
                Some(&mut input),
            )?;
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: BOOL(1),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let result = self.context.VideoProcessorBlt(
                &self.processor,
                &self.view,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            result
        }
    }
}

fn crop(width: u32, height: u32, target_width: u32, target_height: u32) -> RECT {
    let scale = (target_width as f64 / width as f64).max(target_height as f64 / height as f64);
    let visible_width = (target_width as f64 / scale).round() as i32;
    let visible_height = (target_height as f64 / scale).round() as i32;
    let left = (width as i32 - visible_width) / 2;
    let top = (height as i32 - visible_height) / 2;
    RECT {
        left,
        top,
        right: left + visible_width,
        bottom: top + visible_height,
    }
}
