//! Encode the already captured image within the caller's transport budget.
//! Resizing must never trigger another screenshot.

use super::{ScreenCaptureError, ScreenFrame, ScreenGeometry, MAX_FRAME_EDGE};
use objc2::{rc::autoreleasepool, AnyThread};
use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
    CGImage, CGImageAlphaInfo, CGInterpolationQuality,
};
use objc2_foundation::NSDictionary;

// Even a square, uncompressible RGBA preview fits the 256 KiB panel budget
// at this size, including PNG and color profile overhead.
const MIN_RESIZED_FRAME_EDGE: usize = 240;

pub(super) fn encode_frame(
    image: &CGImage,
    byte_limit: usize,
    geometry: ScreenGeometry,
) -> Result<ScreenFrame, ScreenCaptureError> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    let edge = width.max(height);
    if width == 0 || height == 0 || edge > MAX_FRAME_EDGE {
        return Err(ScreenCaptureError::FrameTooLarge);
    }
    let opaque = matches!(
        CGImage::alpha_info(Some(image)),
        CGImageAlphaInfo::None | CGImageAlphaInfo::NoneSkipFirst | CGImageAlphaInfo::NoneSkipLast
    );
    let mut target_edge = edge;
    loop {
        let target_width = (width * target_edge).div_ceil(edge);
        let target_height = (height * target_edge).div_ceil(edge);
        // Do not retain previous attempts' autoreleased bitmap or PNG data.
        let encoded = autoreleasepool(|_| {
            let rendered;
            let input = if target_edge == edge && opaque {
                image
            } else {
                rendered = opaque_image(image, target_width, target_height)?;
                &rendered
            };
            encode_png(input, target_width, target_height, byte_limit, geometry)
        })?;
        if let Some(frame) = encoded {
            return Ok(frame);
        }
        if target_edge <= MIN_RESIZED_FRAME_EDGE {
            return Err(ScreenCaptureError::FrameTooLarge);
        }
        target_edge = (target_edge * 3 / 4).max(MIN_RESIZED_FRAME_EDGE);
    }
}

fn encode_png(
    image: &CGImage,
    width: usize,
    height: usize,
    byte_limit: usize,
    source_geometry: ScreenGeometry,
) -> Result<Option<ScreenFrame>, ScreenCaptureError> {
    let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), image);
    let data = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .ok_or(ScreenCaptureError::Encoding)?;
    if data.len() > byte_limit {
        return Ok(None);
    }
    if data.is_empty() {
        return Err(ScreenCaptureError::Encoding);
    }
    Ok(Some(ScreenFrame {
        source_geometry,
        width,
        height,
        png: data.to_vec(),
    }))
}

fn opaque_image(
    image: &CGImage,
    width: usize,
    height: usize,
) -> Result<CFRetained<CGImage>, ScreenCaptureError> {
    // Core Graphics owns the bounded pixel buffer when data is null.
    let context = unsafe {
        let color_space =
            CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).ok_or(ScreenCaptureError::Encoding)?;
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            0,
            Some(&color_space),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or(ScreenCaptureError::Encoding)?;
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    // Match Windows. Hidden RGB in transparent pixels must never reach the recipient.
    let bounds = CGRect::new(CGPoint::ZERO, CGSize::new(width as f64, height as f64));
    CGContext::set_rgb_fill_color(Some(&context), 0., 0., 0., 1.);
    CGContext::fill_rect(Some(&context), bounds);
    CGContext::draw_image(Some(&context), bounds, Some(image));
    CGBitmapContextCreateImage(Some(&context)).ok_or(ScreenCaptureError::Encoding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{CGBitmapInfo, CGColorRenderingIntent, CGDataProvider};

    fn rgba_image(width: usize, height: usize, rgba: &[u8]) -> CFRetained<CGImage> {
        assert_eq!(rgba.len(), width * height * 4);
        let data = CFData::from_bytes(rgba);
        let provider = CGDataProvider::with_cf_data(Some(&data)).unwrap();
        // The provider retains the complete, tightly packed RGBA rows.
        unsafe {
            let space = CGColorSpace::with_name(Some(kCGColorSpaceSRGB)).unwrap();
            CGImage::new(
                width,
                height,
                8,
                32,
                width * 4,
                Some(&space),
                CGBitmapInfo(CGImageAlphaInfo::Last.0),
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
            .unwrap()
        }
    }

    #[test]
    fn transparent_pixel_has_no_hidden_rgb_in_the_image_to_encode() {
        let source = rgba_image(2, 1, &[255, 0, 0, 0, 255, 0, 0, 255]);
        let opaque = opaque_image(&source, 2, 1).unwrap();
        let provider = CGImage::data_provider(Some(&opaque)).unwrap();
        let bytes = CGDataProvider::data(Some(&provider)).unwrap().to_vec();
        assert_eq!(&bytes[..3], &[0, 0, 0]);
        assert_eq!(&bytes[4..7], &[255, 0, 0]);
    }

    #[test]
    fn a_busy_square_source_fits_the_preview_budget_without_a_second_capture() {
        // Opaque noise is deliberately difficult to compress.
        let mut rgba = vec![255_u8; 512 * 512 * 4];
        let mut seed = 7_u32;
        for pixel in rgba.as_chunks_mut::<4>().0 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            pixel[..3].copy_from_slice(&seed.to_le_bytes()[..3]);
        }
        let source = rgba_image(512, 512, &rgba);
        let original = ScreenGeometry {
            width_points: 256.,
            height_points: 256.,
            point_pixel_scale: 2.,
        };
        let limit = 256 * 1024;
        let preview = encode_frame(&source, limit, original).unwrap();
        assert_eq!(preview.source_geometry, original);
        assert_eq!(preview.width, preview.height);
        assert!(preview.width > 0 && preview.width < 512);
        assert!(preview.png.len() <= limit);
        assert_eq!(&preview.png[16..20], &(preview.width as u32).to_be_bytes());
    }
}
