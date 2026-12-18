//! Passive meeting-share output for a validated source frame and approved text.

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AnyThread, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSFont, NSImage, NSImageAlignment,
    NSImageCacheMode, NSImageScaling, NSImageView, NSLineBreakMode, NSPanel, NSTextField, NSView,
    NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::CFData;
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo,
};
use objc2_foundation::{
    ns_string, MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect,
    NSSize, NSString,
};
use objc2_quartz_core::CATransaction;
use std::cell::Cell;

const MAX_FRAME_EDGE: usize = 2048;
const MAX_FRAME_BYTES: usize = MAX_FRAME_EDGE * MAX_FRAME_EDGE * 4;
const WINDOW_WIDTH: f64 = 960.0;
const WINDOW_HEIGHT: f64 = 540.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PresentationWindowError {
    #[error("The presentation window is hidden or closed.")]
    Inactive,
    #[error("The presentation source frame has invalid dimensions or stride.")]
    InvalidFrame,
    #[error("macOS could not render the presentation source frame.")]
    ImageCreation,
}

struct Surface {
    root: Retained<NSView>,
    image: Retained<NSImageView>,
    answer: Retained<NSTextField>,
}

impl Surface {
    fn new(mtm: MainThreadMarker, frame: NSRect) -> Self {
        let root = NSView::initWithFrame(NSView::alloc(mtm), frame);
        root.setWantsLayer(true);
        if let Some(layer) = root.layer() {
            layer.setBackgroundColor(Some(&background_color().CGColor()));
            layer.setOpaque(true);
        }

        let image = NSImageView::initWithFrame(NSImageView::alloc(mtm), frame);
        image.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        image.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        image.setImageAlignment(NSImageAlignment::AlignCenter);
        image.setEditable(false);
        root.addSubview(&image);

        let answer = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        answer.setFrame(NSRect::new(
            NSPoint::new(24.0, 20.0),
            NSSize::new(WINDOW_WIDTH - 48.0, 112.0),
        ));
        answer.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewMaxYMargin,
        );
        answer.setFont(Some(&NSFont::systemFontOfSize(23.0)));
        answer.setTextColor(Some(&NSColor::whiteColor()));
        answer.setDrawsBackground(true);
        answer.setBackgroundColor(Some(&background_color()));
        answer.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        answer.setMaximumNumberOfLines(4);
        answer.setEditable(false);
        answer.setSelectable(false);
        answer.setHidden(true);
        root.addSubview(&answer);

        Self {
            root,
            image,
            answer,
        }
    }

    fn set_answer(&self, answer: Option<&str>) {
        if let Some(answer) = answer.filter(|text| !text.trim().is_empty()) {
            self.answer.setStringValue(&NSString::from_str(answer));
            self.answer.setHidden(false);
        } else {
            self.answer.setStringValue(ns_string!(""));
            self.answer.setHidden(true);
        }
    }

    fn clear(&self) {
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.image.setImage(None);
        self.set_answer(None);
        self.root.setNeedsDisplay(true);
        self.root.display();
        CATransaction::commit();
        CATransaction::flush();
    }
}

struct CloseState {
    closed: Cell<bool>,
    surface: Surface,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CloseState]
    struct FreelyPresentationDelegate;

    unsafe impl NSObjectProtocol for FreelyPresentationDelegate {}

    unsafe impl NSWindowDelegate for FreelyPresentationDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            self.ivars().closed.set(true);
            self.ivars().surface.clear();
        }
    }
);

/// The owner calls `neutral` before a source replacement, loss or revocation.
/// All AppKit mutation belongs to the constructing main thread.
pub struct PresentationWindow {
    window: Retained<NSPanel>,
    delegate: Retained<FreelyPresentationDelegate>,
}

impl PresentationWindow {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let frame = NSRect::new(NSPoint::ZERO, NSSize::new(WINDOW_WIDTH, WINDOW_HEIGHT));
        let window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            frame,
            NSWindowStyleMask::Titled
                | NSWindowStyleMask::Closable
                | NSWindowStyleMask::Resizable
                | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // The Rust wrapper retains the window until its owner stops the output.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(ns_string!("Freely Presentation"));
        crate::capture_privacy::protect(&window);
        window.setFloatingPanel(false);
        window.setBecomesKeyOnlyIfNeeded(true);
        window.setHidesOnDeactivate(false);
        window.setOpaque(true);
        window.setBackgroundColor(Some(&background_color()));
        window.setContentMinSize(NSSize::new(440.0, 280.0));
        window.center();

        let delegate = FreelyPresentationDelegate::alloc(mtm).set_ivars(CloseState {
            closed: Cell::new(false),
            surface: Surface::new(mtm, frame),
        });
        let delegate: Retained<FreelyPresentationDelegate> =
            unsafe { msg_send![super(delegate), init] };
        window.setContentView(Some(&delegate.ivars().surface.root));
        window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));

        Self { window, delegate }
    }

    pub fn show(&self) {
        if !self.is_closed() {
            self.window.orderFrontRegardless();
        }
    }

    pub fn is_visible(&self) -> bool {
        !self.is_closed() && self.window.isVisible()
    }

    pub fn is_closed(&self) -> bool {
        self.delegate.ivars().closed.get()
    }

    pub fn set_frame(
        &self,
        width: usize,
        height: usize,
        stride: usize,
        bgra: Vec<u8>,
    ) -> Result<(), PresentationWindowError> {
        if !self.is_visible() {
            return Err(PresentationWindowError::Inactive);
        }
        if !valid_bgra(width, height, stride, bgra.len()) {
            self.neutral();
            return Err(PresentationWindowError::InvalidFrame);
        }
        let Some(image) = presentation_image(width, height, stride, &bgra) else {
            self.neutral();
            return Err(PresentationWindowError::ImageCreation);
        };
        drop(bgra);
        self.delegate.ivars().surface.image.setImage(Some(&image));
        self.window.displayIfNeeded();
        Ok(())
    }

    pub fn set_approved_answer(&self, answer: Option<&str>) {
        let surface = &self.delegate.ivars().surface;
        let answer = answer.filter(|_| self.is_visible() && surface.image.image().is_some());
        surface.set_answer(answer);
        self.window.displayIfNeeded();
    }

    pub fn neutral(&self) {
        self.delegate.ivars().surface.clear();
    }

    pub fn hide(&self) {
        self.neutral();
        self.window.orderOut(None);
        CATransaction::flush();
    }
}

impl Drop for PresentationWindow {
    fn drop(&mut self) {
        self.hide();
        self.window.setDelegate(None);
    }
}

fn background_color() -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(0.10, 0.11, 0.12, 1.0)
}

fn valid_bgra(width: usize, height: usize, stride: usize, length: usize) -> bool {
    (1..=MAX_FRAME_EDGE).contains(&width)
        && (1..=MAX_FRAME_EDGE).contains(&height)
        && stride >= width * 4
        && stride.is_multiple_of(4)
        && length <= MAX_FRAME_BYTES
        && stride.checked_mul(height) == Some(length)
}

fn presentation_image(
    width: usize,
    height: usize,
    stride: usize,
    bgra: &[u8],
) -> Option<Retained<NSImage>> {
    // CFData owns a copy, which remains valid for every Core Graphics draw
    // even after the original source frame has been released.
    let data = CFData::from_bytes(bgra);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    // Core Graphics exports its sRGB name as a framework-owned constant.
    let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
    // Layout, stride and backing length have been checked by set_frame.
    // ScreenCaptureKit delivers BGRA in little-endian order.
    let image = unsafe {
        CGImage::new(
            width,
            height,
            8,
            32,
            stride,
            Some(&space),
            CGBitmapInfo(CGImageAlphaInfo::NoneSkipFirst.0 | CGImageByteOrderInfo::Order32Little.0),
            Some(&provider),
            std::ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }?;
    let image = NSImage::initWithCGImage_size(
        NSImage::alloc(),
        &image,
        NSSize::new(width as f64, height as f64),
    );
    image.setCacheMode(NSImageCacheMode::Never);
    Some(image)
}

#[cfg(test)]
mod tests {
    use super::valid_bgra;

    #[test]
    fn window_delegate_registers_the_native_close_selector() {
        use objc2::{sel, ClassType};
        assert!(super::FreelyPresentationDelegate::class()
            .instance_method(sel!(windowWillClose:))
            .is_some());
    }

    #[test]
    fn validates_padded_rows_and_rejects_incomplete_or_oversized_frames() {
        assert!(valid_bgra(1920, 1080, 8192, 8192 * 1080));
        assert!(!valid_bgra(1920, 1080, 8192, 8192 * 1079));
        assert!(!valid_bgra(1920, 1080, 8192, 8192 * 1080 + 4));
        assert!(!valid_bgra(1920, 1080, 7676, 7676 * 1080));
        assert!(!valid_bgra(1, 2, 5, 10));
        assert!(!valid_bgra(2049, 1, 8196, 8196));
        assert!(!valid_bgra(1, 2, usize::MAX - 3, 8));
    }
}
