//! Scales frames and converts their colors with VideoToolbox.

use std::ptr::{self, NonNull};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::*;
use objc2_video_toolbox::*;

use crate::{Color, Matrix, MediaError, Primaries, Transfer, source::Crop};

pub struct Converter {
    session: CFRetained<VTPixelTransferSession>,
    /// Primaries, transfer and matrix, as far as the file names them.
    colors: [Option<&'static CFString>; 3],
    /// The part of each frame to take, as CoreVideo describes it.
    aperture: Option<CFRetained<CFDictionary<CFString, CFNumber>>>,
}

impl Converter {
    /// Converts frames, or the part in `crop`, from the colors of `source` to sRGB.
    /// Where the file says nothing, VideoToolbox takes the matrix of a small picture
    /// for that of BT.601 and of a larger one for BT.709, as players do. Primaries
    /// of standard definition stay as they are. See [`correct_primaries`].
    pub fn new(source: Color, crop: Option<Crop>) -> Result<Self, MediaError> {
        let mut session = ptr::null_mut();
        // SAFETY: the output pointer is writable, and a successful call hands over
        // one reference. The keys and values are strings that belong together.
        unsafe {
            let status = VTPixelTransferSession::create(None, NonNull::from(&mut session));
            let session = NonNull::new(session)
                .filter(|_| status == 0)
                .map(|session| CFRetained::from_raw(session))
                .ok_or(MediaError::Unsupported)?;
            for (key, value) in [
                (
                    kVTPixelTransferPropertyKey_ScalingMode,
                    match crop {
                        Some(_) => kVTScalingMode_CropSourceToCleanAperture,
                        None => kVTScalingMode_Normal,
                    },
                ),
                (
                    kVTPixelTransferPropertyKey_DownsamplingMode,
                    kVTDownsamplingMode_Average,
                ),
                (
                    kVTPixelTransferPropertyKey_DestinationColorPrimaries,
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                ),
                (
                    kVTPixelTransferPropertyKey_DestinationTransferFunction,
                    kCVImageBufferTransferFunction_sRGB,
                ),
                // Read for YCbCr only. GPUI's shader knows no other matrix.
                (
                    kVTPixelTransferPropertyKey_DestinationYCbCrMatrix,
                    kCVImageBufferYCbCrMatrix_ITU_R_601_4,
                ),
            ] {
                VTSessionSetProperty(session.as_ref(), key, Some(value));
            }
            Ok(Self {
                session,
                colors: names(source),
                aperture: crop.map(aperture),
            })
        }
    }

    /// Fills `target` with `frame`, or with the part of it to show.
    pub fn run(&self, frame: &CVPixelBuffer, target: &CVPixelBuffer) -> Result<(), MediaError> {
        // SAFETY: the keys and values are strings that belong together. Nobody
        // else uses the frame yet.
        unsafe {
            let keys = [
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferYCbCrMatrixKey,
            ];
            // The decoder labels every frame, but guesses when only the container
            // knows the colors, and for AV1 even when the stream does.
            for (key, value) in keys.into_iter().zip(self.colors) {
                if let Some(value) = value {
                    frame.set_attachment(key, value, CVAttachmentMode::ShouldPropagate);
                }
            }
            // It also attaches a color space made from its own labels. macOS 15
            // believes that one, and macOS 27 the labels.
            if self.colors.iter().any(Option::is_some) {
                frame.remove_attachment(kCVImageBufferCGColorSpaceKey);
            }
            if let Some(aperture) = &self.aperture {
                let key = kCVImageBufferCleanApertureKey;
                frame.set_attachment(key, aperture, CVAttachmentMode::ShouldPropagate);
            }
            match self.session.transfer_image(frame, target) {
                0 => Ok(()),
                _ => Err(MediaError::Corrupt),
            }
        }
    }
}

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used afterwards.
        unsafe { self.session.invalidate() }
    }
}

/// Offsets are those of the middle, to the right and down.
fn aperture(crop: Crop) -> CFRetained<CFDictionary<CFString, CFNumber>> {
    let offset = |start: u32, length: u32, whole: u32| {
        f64::from(start) + f64::from(length) / 2.0 - f64::from(whole) / 2.0
    };
    let numbers = [
        f64::from(crop.size.0),
        f64::from(crop.size.1),
        offset(crop.start.0, crop.size.0, crop.coded.0),
        offset(crop.start.1, crop.size.1, crop.coded.1),
    ]
    .map(CFNumber::new_f64);
    // SAFETY: the keys are immutable strings exported by CoreVideo.
    unsafe {
        CFDictionary::from_slices(
            &[
                kCVImageBufferCleanApertureWidthKey,
                kCVImageBufferCleanApertureHeightKey,
                kCVImageBufferCleanApertureHorizontalOffsetKey,
                kCVImageBufferCleanApertureVerticalOffsetKey,
            ],
            &numbers.each_ref().map(|number| &**number),
        )
    }
}

fn names(color: Color) -> [Option<&'static CFString>; 3] {
    // SAFETY: these are immutable strings exported by CoreVideo.
    unsafe {
        [
            match color.primaries {
                // What VideoToolbox does with SMPTE C and EBU 3213, which it also
                // guesses for small pictures that name nothing, depends on the
                // version of macOS. BT.709 has nothing to convert.
                Primaries::Bt601
                | Primaries::Bt601Pal
                | Primaries::Unspecified
                | Primaries::Bt709 => Some(kCVImageBufferColorPrimaries_ITU_R_709_2),
                Primaries::DisplayP3 => Some(kCVImageBufferColorPrimaries_P3_D65),
                Primaries::Bt2020 => Some(kCVImageBufferColorPrimaries_ITU_R_2020),
                Primaries::Other => None,
            },
            match color.transfer {
                Transfer::Bt709 => Some(kCVImageBufferTransferFunction_ITU_R_709_2),
                Transfer::Srgb => Some(kCVImageBufferTransferFunction_sRGB),
                Transfer::Pq => Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ),
                Transfer::Hlg => Some(kCVImageBufferTransferFunction_ITU_R_2100_HLG),
                Transfer::Unspecified | Transfer::Other => None,
            },
            match color.matrix {
                Matrix::Bt601 => Some(kCVImageBufferYCbCrMatrix_ITU_R_601_4),
                Matrix::Bt709 => Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2),
                Matrix::Bt2020 => Some(kCVImageBufferYCbCrMatrix_ITU_R_2020),
                Matrix::Unspecified | Matrix::Other => None,
            },
        ]
    }
}

/// Moves sRGB pixels from the primaries of standard definition to those of sRGB.
/// [`Converter`] leaves both kinds alone, because VideoToolbox corrects them in
/// macOS 15 and not in macOS 27. Without this a pure green of PAL differs by 35
/// levels of red from AVFoundation.
pub fn correct_primaries(bgra: &mut [u8], primaries: Primaries) {
    // From linear red, green and blue to the same, with D65 as white in both.
    let rows: [[f32; 3]; 3] = match primaries {
        Primaries::Bt601 => [
            [0.9395, 0.0502, 0.0103],
            [0.0178, 0.9658, 0.0164],
            [-0.0016, -0.0044, 1.0060],
        ],
        Primaries::Bt601Pal => [
            [1.0440, -0.0440, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0118, 0.9882],
        ],
        _ => return,
    };
    let linear: [f32; 256] = std::array::from_fn(|level| {
        let value = level as f32 / 255.0;
        match value <= 0.04045 {
            true => value / 12.92,
            false => ((value + 0.055) / 1.055).powf(2.4),
        }
    });
    let encode = |value: f32| {
        let value = value.clamp(0.0, 1.0);
        let level = match value <= 0.003_130_8 {
            true => value * 12.92,
            false => 1.055 * value.powf(1.0 / 2.4) - 0.055,
        };
        (level * 255.0).round() as u8
    };
    for [blue, green, red, _] in bgra.as_chunks_mut::<4>().0 {
        let from = [*red, *green, *blue].map(|level| linear[usize::from(level)]);
        [*red, *green, *blue] =
            rows.map(|row| encode(row[0] * from[0] + row[1] * from[1] + row[2] * from[2]));
    }
}

/// Turns frames upright, which GPUI cannot do while it draws them.
pub struct Turner(CFRetained<VTPixelRotationSession>);

impl Turner {
    /// `rotation` is clockwise and one of 90, 180 and 270.
    pub fn new(rotation: u16) -> Result<Self, MediaError> {
        let mut session = ptr::null_mut();
        // SAFETY: the output pointer is writable, a successful call hands over one
        // reference, and the key and values belong together.
        unsafe {
            let status = VTPixelRotationSession::create(None, NonNull::from(&mut session));
            let session = NonNull::new(session)
                .filter(|_| status == 0)
                .map(|session| CFRetained::from_raw(session))
                .ok_or(MediaError::Unsupported)?;
            let turn = match rotation {
                90 => kVTRotation_CW90,
                180 => kVTRotation_180,
                _ => kVTRotation_CCW90,
            };
            let key = kVTPixelRotationPropertyKey_Rotation;
            VTSessionSetProperty(session.as_ref(), key, Some(turn));
            Ok(Self(session))
        }
    }

    pub fn run(&self, frame: &CVPixelBuffer, target: &CVPixelBuffer) -> Result<(), MediaError> {
        // SAFETY: both buffers are valid, and nobody else uses the target yet.
        match unsafe { self.0.rotate_image(frame, target) } {
            0 => Ok(()),
            _ => Err(MediaError::Corrupt),
        }
    }
}

impl Drop for Turner {
    fn drop(&mut self) {
        // SAFETY: the session is valid and not used afterwards.
        unsafe { self.0.invalidate() }
    }
}

/// A new buffer in shared memory.
pub fn buffer(
    width: u32,
    height: u32,
    format: u32,
) -> Result<CFRetained<CVPixelBuffer>, MediaError> {
    // The pool goes, and the buffer stays.
    Pool::new(width, height, format)?
        .take(1)?
        .ok_or(MediaError::TooLarge)
}

/// Reuses buffers in shared memory. One returns to the pool when its last
/// reference is gone, which includes those of the GPU.
pub struct Pool(CFRetained<CVPixelBufferPool>);

impl Pool {
    pub fn new(width: u32, height: u32, format: u32) -> Result<Self, MediaError> {
        let surface = CFDictionary::<CFString, CFType>::empty();
        let number = |value: u32| CFNumber::new_i64(value.into());
        let (width, height, format) = (number(width), number(height), number(format));
        let mut pool = ptr::null_mut();
        // SAFETY: the attributes have the documented types, the output pointer is
        // writable, and a successful call hands over one reference.
        unsafe {
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVPixelBufferWidthKey,
                    kCVPixelBufferHeightKey,
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ],
                &[
                    width.as_ref(),
                    height.as_ref(),
                    format.as_ref(),
                    surface.as_ref(),
                    CFBoolean::new(true),
                ],
            );
            let status = CVPixelBufferPool::create(
                None,
                None,
                Some(attributes.as_opaque()),
                NonNull::from(&mut pool),
            );
            NonNull::new(pool)
                .filter(|_| status == 0)
                .map(|pool| Self(CFRetained::from_raw(pool)))
                .ok_or(MediaError::TooLarge)
        }
    }

    /// `None` while `limit` buffers are in use.
    pub fn take(&self, limit: usize) -> Result<Option<CFRetained<CVPixelBuffer>>, MediaError> {
        let limit = CFNumber::new_i64(limit as i64);
        let mut buffer = ptr::null_mut();
        // SAFETY: as in `new`.
        unsafe {
            let attributes = CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPoolAllocationThresholdKey],
                &[limit.as_ref()],
            );
            let status = CVPixelBufferPool::create_pixel_buffer_with_aux_attributes(
                None,
                &self.0,
                Some(attributes.as_opaque()),
                NonNull::from(&mut buffer),
            );
            if status == kCVReturnWouldExceedAllocationThreshold {
                return Ok(None);
            }
            NonNull::new(buffer)
                .filter(|_| status == 0)
                .map(|buffer| Some(CFRetained::from_raw(buffer)))
                .ok_or(MediaError::TooLarge)
        }
    }
}
