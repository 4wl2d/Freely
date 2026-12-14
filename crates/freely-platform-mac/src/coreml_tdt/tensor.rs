//! Core ML owns tensor storage. Access it only inside synchronous byte callbacks,
//! using the strides of the actual backing buffer and checking the furthest
//! addressed scalar before copying. The TDT model has at most three axes.

use block2::StackBlock;
use freely_stt::tdt::{EncodedFrames, ENCODER_HIDDEN_SIZE};
use freely_stt::SttError;
use objc2_core_ml::{MLMultiArray, MLMultiArrayDataType};
use objc2_foundation::{NSArray, NSNumber};
use std::cell::Cell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::NonNull;

fn invalid_layout() -> SttError {
    SttError::InferenceFailed("unexpected Core ML tensor layout".into())
}

pub(super) fn write_i32_scalar(array: &MLMultiArray, value: i32) -> Result<(), SttError> {
    // SAFETY: a one-element array always admits index zero.
    unsafe {
        if array.count() != 1 || array.dataType() != MLMultiArrayDataType::Int32 {
            return Err(invalid_layout());
        }
        array.setObject_atIndexedSubscript(&NSNumber::new_i32(value), 0);
    }
    Ok(())
}

pub(super) fn read_i32_scalar(array: &MLMultiArray) -> Result<i32, SttError> {
    // SAFETY: the model can encode a single index either as Int32 or float.
    unsafe {
        if array.count() != 1 {
            return Err(invalid_layout());
        }
        match array.dataType() {
            MLMultiArrayDataType::Int32 => Ok(array.objectAtIndexedSubscript(0).intValue()),
            MLMultiArrayDataType::Float32 | MLMultiArrayDataType::Float64 => {
                Ok(array.objectAtIndexedSubscript(0).doubleValue() as i32)
            }
            _ => Err(invalid_layout()),
        }
    }
}

pub(super) fn read_f32_scalar(array: &MLMultiArray) -> Result<f32, SttError> {
    // SAFETY: validate shape and type before reading the only element.
    unsafe {
        if array.count() == 1
            && matches!(
                array.dataType(),
                MLMultiArrayDataType::Float32 | MLMultiArrayDataType::Float64
            )
        {
            Ok(array.objectAtIndexedSubscript(0).floatValue())
        } else {
            Err(invalid_layout())
        }
    }
}

#[derive(Clone, Copy)]
struct Layout {
    dimensions: [usize; 3],
    strides: [usize; 3],
}

impl Layout {
    fn checked(
        array: &MLMultiArray,
        strides: &NSArray<NSNumber>,
        bytes: NonNull<c_void>,
        byte_count: isize,
    ) -> Result<Self, SttError> {
        let shape = unsafe { array.shape() };
        let rank = shape.count();
        if !(1..=3).contains(&rank)
            || strides.count() != rank
            || unsafe { array.dataType() } != MLMultiArrayDataType::Float32
            || !bytes.cast::<f32>().as_ptr().is_aligned()
        {
            return Err(invalid_layout());
        }
        // Normalize vectors and matrices to three dimensions with leading ones.
        let mut layout = Self {
            dimensions: [1; 3],
            strides: [0; 3],
        };
        for i in 0..rank {
            let axis = 3 - rank + i;
            layout.dimensions[axis] = usize::try_from(shape.objectAtIndex(i).integerValue())
                .map_err(|_| invalid_layout())?;
            layout.strides[axis] = usize::try_from(strides.objectAtIndex(i).integerValue())
                .map_err(|_| invalid_layout())?;
        }
        let storage = usize::try_from(byte_count).map_err(|_| invalid_layout())? / size_of::<f32>();
        layout.check_storage(storage)?;
        Ok(layout)
    }

    fn check_storage(self, storage: usize) -> Result<(), SttError> {
        let mut required = 1usize;
        let mut count = 1usize;
        for (dimension, stride) in self.dimensions.into_iter().zip(self.strides) {
            if dimension == 0 || (dimension > 1 && stride == 0) {
                return Err(invalid_layout());
            }
            count = count.checked_mul(dimension).ok_or_else(invalid_layout)?;
            let extent = (dimension - 1)
                .checked_mul(stride)
                .ok_or_else(invalid_layout)?;
            required = required.checked_add(extent).ok_or_else(invalid_layout)?;
        }
        if required > storage || count > storage {
            return Err(invalid_layout());
        }
        Ok(())
    }

    fn count(self) -> usize {
        self.dimensions.iter().product()
    }

    fn contiguous(self) -> bool {
        let mut step = 1;
        for (dimension, stride) in self.dimensions.into_iter().zip(self.strides).rev() {
            if dimension > 1 && step != stride {
                return false;
            }
            step *= dimension;
        }
        true
    }

    fn offsets(self) -> impl Iterator<Item = usize> {
        let [batches, rows, columns] = self.dimensions;
        let [batch_stride, row_stride, column_stride] = self.strides;
        (0..batches).flat_map(move |batch| {
            (0..rows).flat_map(move |row| {
                let start = batch * batch_stride + row * row_stride;
                (0..columns).map(move |column| start + column * column_stride)
            })
        })
    }

    // SAFETY: source must be the callback buffer validated by this layout.
    // Never make a Rust slice over potentially uninitialized row padding.
    unsafe fn copy_into(self, source: *const f32, dst: &mut [f32]) -> Result<(), SttError> {
        if self.count() != dst.len() {
            return Err(invalid_layout());
        }
        if self.contiguous() {
            unsafe { std::ptr::copy_nonoverlapping(source, dst.as_mut_ptr(), dst.len()) };
        } else {
            for (out, offset) in dst.iter_mut().zip(self.offsets()) {
                *out = unsafe { *source.add(offset) };
            }
        }
        Ok(())
    }
}

fn read_floats<T>(
    array: &MLMultiArray,
    read: impl FnOnce(Layout, *const f32) -> Result<T, SttError>,
) -> Result<T, SttError> {
    // Core ML invokes a nonescaping block once. Take the Rust callback only once
    // even if the native implementation violates that contract.
    let read = Cell::new(Some(read));
    let result = Cell::new(None);
    let block = StackBlock::new(|bytes: NonNull<c_void>, byte_count: isize| {
        let Some(read) = read.take() else { return };
        let strides = unsafe { array.strides() };
        let layout = Layout::checked(array, &strides, bytes, byte_count);
        result.set(Some(
            layout.and_then(|layout| read(layout, bytes.cast().as_ptr())),
        ));
    });
    unsafe { array.getBytesWithHandler(&block) };
    result.into_inner().ok_or_else(invalid_layout)?
}

pub(super) fn read_f32(array: &MLMultiArray, dst: &mut [f32]) -> Result<(), SttError> {
    read_floats(array, |layout, source| {
        // SAFETY: the source is valid for this callback and dst is independent.
        unsafe { layout.copy_into(source, dst) }
    })
}

pub(super) fn read_encoder(
    array: &MLMultiArray,
    valid_len: usize,
) -> Result<EncodedFrames, SttError> {
    if unsafe { array.shape() }.count() != 3 {
        return Err(invalid_layout());
    }
    read_floats(array, |mut layout, source| {
        // Normalize either [1, hidden, time] or [1, time, hidden] to frame-major
        // order by swapping axes, without copying the padded tail.
        if layout.dimensions[0] != 1 {
            return Err(invalid_layout());
        }
        if layout.dimensions[1] == ENCODER_HIDDEN_SIZE {
            layout.dimensions.swap(1, 2);
            layout.strides.swap(1, 2);
        } else if layout.dimensions[2] != ENCODER_HIDDEN_SIZE {
            return Err(invalid_layout());
        }
        let frames = valid_len.min(layout.dimensions[1]);
        layout.dimensions[1] = frames;
        let mut data = vec![0.0; layout.count()];
        // SAFETY: axis permutation preserves the checked span. Truncating the
        // time axis only reduces it, and data is newly allocated.
        unsafe { layout.copy_into(source, &mut data)? };
        Ok(EncodedFrames {
            data,
            valid_frames: frames,
            hidden_size: ENCODER_HIDDEN_SIZE,
        })
    })
}

pub(super) fn write_f32(array: &MLMultiArray, src: &[f32]) -> Result<(), SttError> {
    write_padded_f32(array, src, src.len())
}

/// Copy a prefix and clear the previous prediction's tail. A fixed expected
/// size prevents a differently shaped model from silently truncating audio.
pub(super) fn write_padded_f32(
    array: &MLMultiArray,
    src: &[f32],
    expected: usize,
) -> Result<(), SttError> {
    if src.len() > expected {
        return Err(invalid_layout());
    }
    let result = Cell::new(None);
    let block = StackBlock::new(
        |bytes: NonNull<c_void>, byte_count: isize, strides: NonNull<NSArray<NSNumber>>| {
            // A mutable request may switch backing buffers, so use the callback's
            // strides rather than the array property queried before the write.
            let layout = Layout::checked(array, unsafe { strides.as_ref() }, bytes, byte_count);
            result.set(Some(layout.and_then(|layout| {
                if layout.count() != expected {
                    return Err(invalid_layout());
                }
                let destination = bytes.cast::<f32>().as_ptr();
                // SAFETY: the worker serializes this scratch array's use. The
                // checked span covers every offset and src is a separate Rust slice.
                if layout.contiguous() {
                    unsafe {
                        std::ptr::copy_nonoverlapping(src.as_ptr(), destination, src.len());
                        if src.len() < expected {
                            destination
                                .add(src.len())
                                .write_bytes(0, expected - src.len());
                        }
                    }
                } else {
                    for (index, offset) in layout.offsets().enumerate() {
                        let value = src.get(index).copied().unwrap_or(0.0);
                        unsafe { *destination.add(offset) = value };
                    }
                }
                Ok(())
            })));
        },
    );
    unsafe { array.getMutableBytesWithHandler(&block) };
    result.into_inner().ok_or_else(invalid_layout)?
}
