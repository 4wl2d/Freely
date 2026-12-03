use super::{
    configuration::{MAX_HEIGHT, MAX_WIDTH},
    PresentationFrame,
};
use crate::screen_capture::ScreenCaptureError;
use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use objc2_core_media::CMSampleBuffer;
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, kCVReturnSuccess, CVPixelBuffer, CVPixelBufferGetBaseAddress,
    CVPixelBufferGetBytesPerRow, CVPixelBufferGetDataSize, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferIsPlanar,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_screen_capture_kit::{SCFrameStatus, SCStreamFrameInfoStatus};

pub(super) fn status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    // ScreenCaptureKit specifies an NSArray of status dictionaries. Type check each
    // value before using it, and do not create an empty attachments array.
    let attachments = unsafe { sample.sample_attachments_array(false)? };
    let first = unsafe { attachments.cast_unchecked::<CFType>() }.get(0)?;
    let dictionary = first.downcast::<CFDictionary>().ok()?;
    let dictionary = unsafe { dictionary.cast_unchecked::<CFString, CFType>() };
    let key: &CFString = unsafe { SCStreamFrameInfoStatus }.as_ref();
    let value = dictionary.get(key)?.downcast::<CFNumber>().ok()?;
    value.as_isize().map(SCFrameStatus)
}

pub(super) fn copy_frame(
    sample: &CMSampleBuffer,
    generation: u64,
) -> Result<PresentationFrame, ScreenCaptureError> {
    if !unsafe { sample.is_valid() && sample.data_is_ready() } {
        return Err(ScreenCaptureError::SourceUnavailable);
    }
    let image = unsafe { sample.image_buffer() }.ok_or(ScreenCaptureError::SourceUnavailable)?;
    let pixels: &CVPixelBuffer = &image;
    if CVPixelBufferGetPixelFormatType(pixels) != kCVPixelFormatType_32BGRA
        || CVPixelBufferIsPlanar(pixels)
    {
        return Err(ScreenCaptureError::Encoding);
    }
    let (width, height) = (
        CVPixelBufferGetWidth(pixels),
        CVPixelBufferGetHeight(pixels),
    );
    if width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT {
        return Err(ScreenCaptureError::FrameTooLarge);
    }
    let _lock = PixelReadLock::new(pixels)?;
    let base = CVPixelBufferGetBaseAddress(pixels).cast::<u8>();
    let stride = CVPixelBufferGetBytesPerRow(pixels);
    let row_bytes = width * 4;
    let data_size = stride
        .checked_mul(height - 1)
        .and_then(|last| last.checked_add(row_bytes));
    if base.is_null()
        || stride < row_bytes
        || data_size.is_none_or(|size| {
            size > CVPixelBufferGetDataSize(pixels) || size > isize::MAX as usize
        })
    {
        return Err(ScreenCaptureError::Encoding);
    }
    let mut bgra = Vec::with_capacity(row_bytes * height);
    for row in 0..height {
        // The read-only lock and size checks keep the source rows valid until copied.
        let bytes = unsafe { std::slice::from_raw_parts(base.add(row * stride), row_bytes) };
        bgra.extend_from_slice(bytes);
    }
    Ok(PresentationFrame {
        generation,
        width,
        height,
        bgra,
    })
}

struct PixelReadLock<'a>(&'a CVPixelBuffer);

impl<'a> PixelReadLock<'a> {
    fn new(pixels: &'a CVPixelBuffer) -> Result<Self, ScreenCaptureError> {
        let status =
            unsafe { CVPixelBufferLockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) };
        if status == kCVReturnSuccess {
            Ok(Self(pixels))
        } else {
            Err(ScreenCaptureError::Encoding)
        }
    }
}

impl Drop for PixelReadLock<'_> {
    fn drop(&mut self) {
        unsafe { CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::ReadOnly) };
    }
}
