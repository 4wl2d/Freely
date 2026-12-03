use super::ScreenContextError;
use freely_llm::ImageAdmission;
use freely_platform_win::screen_capture::{ScreenCaptureError, ScreenFrame};
use image::codecs::png::PngEncoder;
use image::{imageops, ExtendedColorType, ImageEncoder, RgbaImage};
use std::io::{self, Write};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::task::AbortHandle;

const MAX_CAPTURE_EDGE: u32 = 8192;
const MAX_CAPTURE_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_PNG_EDGE: u32 = 2048;
const MAX_PNG_BYTES: usize = 4 * 1024 * 1024;
const MIN_RETRY_EDGE: u32 = 512;

pub(super) struct EncodedFrame {
    pub(super) png: Vec<u8>,
    pub(super) width: usize,
    pub(super) height: usize,
}

struct PendingEncode {
    frame: ScreenFrame,
    admitted: ImageAdmission,
}

pub(super) async fn encode(
    frame: ScreenFrame,
    admitted: ImageAdmission,
) -> Result<EncodedFrame, ScreenContextError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_cancelled = cancelled.clone();
    let pending = PendingEncode { frame, admitted };
    let task = tokio::task::spawn_blocking(move || {
        // Capture the input as one value so an aborted queued job drops the
        // frame before its admission.
        let input = pending;
        let result = if (input.admitted)() {
            encode_frame(input.frame, &worker_cancelled)
        } else {
            Err(ScreenContextError::Stale)
        };
        // Keep the admission with the produced bytes until the caller receives
        // them or Tokio drops the result of the cancelled wait.
        (result, input.admitted)
    });
    let _cancel = CancelEncode {
        cancelled,
        abort: task.abort_handle(),
    };
    let (result, _admitted) = task
        .await
        .map_err(|_| ScreenContextError::Native(ScreenCaptureError::WorkerStopped))?;
    result
}

struct CancelEncode {
    cancelled: Arc<AtomicBool>,
    abort: AbortHandle,
}

impl Drop for CancelEncode {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.abort.abort();
    }
}

fn encode_frame(
    mut frame: ScreenFrame,
    cancelled: &AtomicBool,
) -> Result<EncodedFrame, ScreenContextError> {
    let width = frame.size.width;
    let height = frame.size.height;
    let edge = width.max(height);
    let pixels = u64::from(width) * u64::from(height);
    if edge > MAX_CAPTURE_EDGE || pixels > MAX_CAPTURE_PIXELS {
        return Err(ScreenContextError::Native(
            ScreenCaptureError::FrameTooLarge,
        ));
    }
    let row_bytes = width as usize * 4;
    if pixels == 0 || frame.bgra.len() != row_bytes * height as usize {
        return Err(ScreenContextError::Native(ScreenCaptureError::InvalidFrame));
    }

    for row in frame.bgra.chunks_exact_mut(row_bytes) {
        ensure_active(cancelled)?;
        for pixel in row.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            // Flatten on black before preview or upload. A transparent source
            // pixel cannot carry hidden RGB channels in the encoded image.
            let alpha = u16::from(pixel[3]);
            for channel in &mut pixel[..3] {
                *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
            }
            pixel[3] = 255;
        }
    }
    let image = RgbaImage::from_raw(width, height, frame.bgra)
        .ok_or(ScreenContextError::Native(ScreenCaptureError::InvalidFrame))?;
    let mut target_edge = edge.min(MAX_PNG_EDGE);
    loop {
        ensure_active(cancelled)?;
        let resized;
        let image = if target_edge == edge {
            &image
        } else {
            resized = imageops::thumbnail(
                &image,
                (width * target_edge).div_ceil(edge),
                (height * target_edge).div_ceil(edge),
            );
            &resized
        };
        ensure_active(cancelled)?;
        let mut output = PngBuffer {
            data: Vec::new(),
            exceeded: false,
            cancelled,
        };
        let encoded = PngEncoder::new(&mut output).write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            ExtendedColorType::Rgba8,
        );
        ensure_active(cancelled)?;
        // The pinned PNG writer emits its ending chunk during drop, where it
        // cannot return a write error to PngEncoder.
        if encoded.is_ok() && !output.exceeded {
            return Ok(EncodedFrame {
                png: output.data,
                width: image.width() as usize,
                height: image.height() as usize,
            });
        }
        if !output.exceeded {
            return Err(ScreenContextError::Encoding);
        }
        if target_edge <= MIN_RETRY_EDGE {
            return Err(ScreenContextError::Native(
                ScreenCaptureError::FrameTooLarge,
            ));
        }
        target_edge = (target_edge * 3 / 4).max(MIN_RETRY_EDGE);
    }
}

fn ensure_active(cancelled: &AtomicBool) -> Result<(), ScreenContextError> {
    if cancelled.load(Ordering::Acquire) {
        return Err(ScreenContextError::Native(ScreenCaptureError::Cancelled));
    }
    Ok(())
}

struct PngBuffer<'a> {
    data: Vec<u8>,
    exceeded: bool,
    cancelled: &'a AtomicBool,
}

impl Write for PngBuffer<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("screen encoding cancelled"));
        }
        if bytes.len() > MAX_PNG_BYTES - self.data.len() {
            self.exceeded = true;
            return Err(io::Error::other("screen PNG exceeds the byte limit"));
        }
        let needed = self.data.len() + bytes.len();
        if needed > self.data.capacity() {
            let capacity = needed.max(self.data.capacity() * 2).min(MAX_PNG_BYTES);
            self.data.reserve_exact(capacity - self.data.len());
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freely_platform_win::screen_capture::ScreenSize;

    fn frame(width: u32, height: u32, bgra: Vec<u8>) -> ScreenFrame {
        ScreenFrame {
            size: ScreenSize { width, height },
            bgra,
        }
    }

    #[test]
    fn corrects_bgra_channel_order_and_masks_transparent_pixel_colors() {
        let source = frame(
            2,
            2,
            vec![
                5, 10, 20, 255, 250, 120, 60, 0, 8, 16, 32, 128, 0, 25, 50, 255,
            ],
        );
        let encoded = encode_frame(source, &AtomicBool::new(false)).unwrap();
        assert_eq!((encoded.width, encoded.height), (2, 2));
        let decoded = image::load_from_memory_with_format(&encoded.png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(
            decoded.into_raw(),
            vec![20, 10, 5, 255, 0, 0, 0, 255, 16, 8, 4, 255, 50, 25, 0, 255]
        );
    }

    #[test]
    fn rejects_malformed_and_oversized_frames_before_encoding() {
        let cancelled = AtomicBool::new(false);
        assert!(matches!(
            encode_frame(frame(0, 1, vec![]), &cancelled),
            Err(ScreenContextError::Native(ScreenCaptureError::InvalidFrame))
        ));
        assert!(matches!(
            encode_frame(frame(2, 2, vec![0; 15]), &cancelled),
            Err(ScreenContextError::Native(ScreenCaptureError::InvalidFrame))
        ));
        assert!(matches!(
            encode_frame(frame(MAX_CAPTURE_EDGE + 1, 1, vec![]), &cancelled),
            Err(ScreenContextError::Native(
                ScreenCaptureError::FrameTooLarge
            ))
        ));
        assert!(matches!(
            encode_frame(
                frame(MAX_CAPTURE_EDGE, MAX_CAPTURE_EDGE, vec![]),
                &cancelled
            ),
            Err(ScreenContextError::Native(
                ScreenCaptureError::FrameTooLarge
            ))
        ));
    }

    #[test]
    fn preserves_nonzero_portrait_extent_under_the_png_edge_limit() {
        let source = frame(1, 4096, [10, 20, 30, 255].repeat(4096));
        let encoded = encode_frame(source, &AtomicBool::new(false)).unwrap();
        assert_eq!((encoded.width, encoded.height), (1, MAX_PNG_EDGE as usize));
        let decoded = image::load_from_memory_with_format(&encoded.png, image::ImageFormat::Png)
            .unwrap()
            .into_rgba8();
        assert_eq!(decoded.dimensions(), (1, MAX_PNG_EDGE));
        assert_eq!(decoded.get_pixel(0, MAX_PNG_EDGE - 1).0, [30, 20, 10, 255]);
    }

    #[test]
    fn byte_limit_and_cancellation_stop_output() {
        let cancelled = AtomicBool::new(false);
        let mut output = PngBuffer {
            data: vec![0; MAX_PNG_BYTES - 1],
            exceeded: false,
            cancelled: &cancelled,
        };
        output.write_all(&[1]).unwrap();
        assert_eq!(output.data.len(), MAX_PNG_BYTES);
        assert!(output.write_all(&[2]).is_err());
        assert!(output.exceeded);
        assert_eq!(output.data.len(), MAX_PNG_BYTES);

        cancelled.store(true, Ordering::Release);
        assert!(matches!(
            encode_frame(frame(1, 1, vec![0; 4]), &cancelled),
            Err(ScreenContextError::Native(ScreenCaptureError::Cancelled))
        ));
    }
}
