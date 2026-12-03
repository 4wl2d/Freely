//! Capture stills of picker-granted items and stream explicit external windows.
//! Frame bytes stay in memory and are not shared by this module.

#[cfg(target_os = "windows")]
mod native;
#[cfg(target_os = "windows")]
pub use native::{
    capture_qa_compositor, graphics_capture_supported, pick_screen_source, qa_compositor_displays,
    screen_captures_drained, set_screen_captures_blocked, CompositorSample,
    ScreenSourceClosedSubscription, WindowsScreenSource,
};
#[cfg(target_os = "windows")]
pub use native::{presentation_windows, PresentationWindow, WindowsPresentationCapture};

const MAX_FRAME_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_FRAME_SIDE: u32 = 8192;
const BYTES_PER_PIXEL: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenSize {
    pub width: u32,
    pub height: u32,
}

/// A region measured in physical pixels from the upper-left of the chosen item.
/// Capture rejects the region if the source has resized since it was previewed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenCrop {
    pub preview_size: ScreenSize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub struct ScreenFrame {
    pub size: ScreenSize,
    /// Tightly packed, top-down, 8-bit BGRA rows.
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ScreenCaptureError {
    #[error("Windows Graphics Capture is unavailable on this device.")]
    Unsupported,
    #[error("Open the Windows capture picker from a Freely window.")]
    MissingOwner,
    #[error("The chosen screen source is no longer available. Choose it again.")]
    SourceUnavailable,
    #[error("The chosen screen source has resized. Preview it again.")]
    SourceResized,
    #[error("The crop is outside the chosen screen source.")]
    InvalidCrop,
    #[error("The chosen screen source exceeds the capture size limit.")]
    FrameTooLarge,
    #[error("The captured frame has an unsupported layout.")]
    InvalidFrame,
    #[error("A capture is already running for the chosen screen source.")]
    Busy,
    #[error("Screen capture is suspended while Freely is hidden for display sharing.")]
    Suspended,
    #[error("Screen capture was cancelled.")]
    Cancelled,
    #[error("Windows did not return a screen frame in time.")]
    TimedOut,
    #[error("The screen capture worker stopped unexpectedly.")]
    WorkerStopped,
    #[error("Windows denied screen capture for the chosen source.")]
    AccessDenied,
    #[error("Windows screen capture failed (HRESULT {0:#010x}).")]
    Native(u32),
}

pub enum PresentationUpdate {
    /// No newer frame is ready.
    Waiting,
    Frame(ScreenFrame),
    /// The source cannot be used again through this capture.
    Lost(ScreenCaptureError),
    Stopped,
}

impl PresentationUpdate {
    fn is_live(&self) -> bool {
        matches!(self, Self::Waiting | Self::Frame(_))
    }

    fn publish(&mut self, frame: ScreenFrame) {
        if !self.is_live() {
            return;
        }
        match frame.size.packed_len() {
            Ok(len) if frame.bgra.len() == len => *self = Self::Frame(frame),
            Ok(_) => self.lose(ScreenCaptureError::InvalidFrame),
            Err(error) => self.lose(error),
        }
    }

    fn clear_frame(&mut self) {
        if matches!(self, Self::Frame(_)) {
            *self = Self::Waiting;
        }
    }

    fn lose(&mut self, error: ScreenCaptureError) {
        if self.is_live() {
            *self = Self::Lost(error);
        }
    }

    fn stop(&mut self) {
        if self.is_live() {
            *self = Self::Stopped;
        }
    }

    fn take_update(&mut self) -> Self {
        match self {
            Self::Frame(_) => std::mem::replace(self, Self::Waiting),
            Self::Waiting => Self::Waiting,
            Self::Lost(error) => Self::Lost(*error),
            Self::Stopped => Self::Stopped,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CopyRegion {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl ScreenSize {
    fn check_frame(self) -> Result<(), ScreenCaptureError> {
        if self.width == 0 || self.height == 0 {
            return Err(ScreenCaptureError::SourceUnavailable);
        }
        let pixels = u64::from(self.width) * u64::from(self.height);
        if self.width > MAX_FRAME_SIDE || self.height > MAX_FRAME_SIDE || pixels > MAX_FRAME_PIXELS
        {
            return Err(ScreenCaptureError::FrameTooLarge);
        }
        Ok(())
    }

    fn packed_len(self) -> Result<usize, ScreenCaptureError> {
        self.check_frame()?;
        Ok(self.width as usize * self.height as usize * BYTES_PER_PIXEL)
    }
}

impl CopyRegion {
    fn for_frame(size: ScreenSize, crop: Option<ScreenCrop>) -> Result<Self, ScreenCaptureError> {
        size.check_frame()?;
        let Some(crop) = crop else {
            return Ok(Self {
                left: 0,
                top: 0,
                right: size.width,
                bottom: size.height,
            });
        };
        if crop.preview_size != size {
            return Err(ScreenCaptureError::SourceResized);
        }
        let right = crop
            .x
            .checked_add(crop.width)
            .ok_or(ScreenCaptureError::InvalidCrop)?;
        let bottom = crop
            .y
            .checked_add(crop.height)
            .ok_or(ScreenCaptureError::InvalidCrop)?;
        if crop.width == 0 || crop.height == 0 || right > size.width || bottom > size.height {
            return Err(ScreenCaptureError::InvalidCrop);
        }
        Ok(Self {
            left: crop.x,
            top: crop.y,
            right,
            bottom,
        })
    }

    fn size(self) -> ScreenSize {
        ScreenSize {
            width: self.right - self.left,
            height: self.bottom - self.top,
        }
    }
}

/// Determine the valid mapped byte range through the last pixel, excluding any
/// GPU row padding after it. A 2D mapping need not report a usable depth pitch.
fn mapped_layout(size: ScreenSize, row_pitch: usize) -> Result<(usize, usize), ScreenCaptureError> {
    size.check_frame()?;
    let row_bytes = size.width as usize * BYTES_PER_PIXEL;
    if row_pitch < row_bytes {
        return Err(ScreenCaptureError::InvalidFrame);
    }
    let bytes_through_last_pixel = row_pitch
        .checked_mul(size.height as usize - 1)
        .and_then(|padding_and_rows| padding_and_rows.checked_add(row_bytes))
        .filter(|size| *size <= isize::MAX as usize)
        .ok_or(ScreenCaptureError::InvalidFrame)?;
    Ok((row_bytes, bytes_through_last_pixel))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISPLAY: ScreenSize = ScreenSize {
        width: 2560,
        height: 1440,
    };
    const CROP: ScreenCrop = ScreenCrop {
        preview_size: DISPLAY,
        x: 2400,
        y: 1260,
        width: 160,
        height: 180,
    };

    #[test]
    fn crop_uses_exact_source_coordinates_including_edge_pixels() {
        let area = CopyRegion::for_frame(DISPLAY, Some(CROP)).unwrap();
        assert_eq!(
            area,
            CopyRegion {
                left: 2400,
                top: 1260,
                right: 2560,
                bottom: 1440
            }
        );
        assert_eq!(
            area.size(),
            ScreenSize {
                width: 160,
                height: 180
            }
        );
        assert_eq!(
            CopyRegion::for_frame(DISPLAY, None).unwrap().size(),
            DISPLAY
        );
    }

    #[test]
    fn stale_and_invalid_crop_never_widen_to_the_full_source() {
        assert_eq!(
            CopyRegion::for_frame(
                ScreenSize {
                    width: 2559,
                    ..DISPLAY
                },
                Some(CROP)
            ),
            Err(ScreenCaptureError::SourceResized),
        );
        for invalid in [
            ScreenCrop { width: 161, ..CROP },
            ScreenCrop {
                x: u32::MAX,
                ..CROP
            },
            ScreenCrop { height: 0, ..CROP },
        ] {
            assert_eq!(
                CopyRegion::for_frame(DISPLAY, Some(invalid)),
                Err(ScreenCaptureError::InvalidCrop),
            );
        }
    }

    #[test]
    fn frame_pool_and_cpu_mapping_inputs_are_bounded() {
        assert_eq!(
            CopyRegion::for_frame(
                ScreenSize {
                    width: 7680,
                    height: 4320
                },
                None
            ),
            Err(ScreenCaptureError::FrameTooLarge),
        );
        let size = ScreenSize {
            width: 3,
            height: 2,
        };
        assert_eq!(mapped_layout(size, 16), Ok((12, 28)));
        assert_eq!(
            mapped_layout(size, 11),
            Err(ScreenCaptureError::InvalidFrame)
        );
        assert_eq!(
            mapped_layout(size, usize::MAX),
            Err(ScreenCaptureError::InvalidFrame)
        );
    }

    fn frame(byte: u8) -> ScreenFrame {
        ScreenFrame {
            size: ScreenSize {
                width: 2,
                height: 1,
            },
            bgra: vec![byte; 8],
        }
    }

    #[test]
    fn presentation_takes_only_the_newest_frame_and_loss_is_sticky() {
        let mut slot = PresentationUpdate::Waiting;
        slot.publish(frame(1));
        slot.publish(frame(2));
        let PresentationUpdate::Frame(newest) = slot.take_update() else {
            panic!("newest frame was not available");
        };
        assert_eq!(newest.bgra, vec![2; 8]);
        assert!(matches!(slot.take_update(), PresentationUpdate::Waiting));

        slot.publish(frame(3));
        slot.lose(ScreenCaptureError::SourceUnavailable);
        slot.publish(frame(4));
        slot.lose(ScreenCaptureError::WorkerStopped);
        slot.stop();
        assert!(matches!(
            slot.take_update(),
            PresentationUpdate::Lost(ScreenCaptureError::SourceUnavailable)
        ));
    }

    #[test]
    fn presentation_resize_clears_its_slot_and_stop_rejects_late_frames() {
        let mut slot = PresentationUpdate::Waiting;
        slot.publish(frame(1));
        slot.clear_frame();
        assert!(matches!(slot.take_update(), PresentationUpdate::Waiting));
        slot.publish(frame(2));
        slot.stop();
        slot.publish(frame(3));
        slot.lose(ScreenCaptureError::SourceUnavailable);
        assert!(matches!(slot.take_update(), PresentationUpdate::Stopped));
    }

    #[test]
    fn presentation_rejects_unpacked_or_oversized_frames() {
        let mut slot = PresentationUpdate::Waiting;
        let mut malformed = frame(0);
        malformed.bgra.pop();
        slot.publish(malformed);
        assert!(matches!(
            slot.take_update(),
            PresentationUpdate::Lost(ScreenCaptureError::InvalidFrame)
        ));

        let mut slot = PresentationUpdate::Waiting;
        let mut oversized = frame(0);
        oversized.size.width = MAX_FRAME_SIDE + 1;
        slot.publish(oversized);
        assert!(matches!(
            slot.take_update(),
            PresentationUpdate::Lost(ScreenCaptureError::FrameTooLarge)
        ));
    }
}
