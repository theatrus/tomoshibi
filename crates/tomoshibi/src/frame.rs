//! A guide camera frame.

use std::fmt;

/// A rectangle in pixels. `x` and `y` are the top-left pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn left(&self) -> i32 {
        self.x
    }

    /// The last column inside the rectangle.
    pub fn right(&self) -> i32 {
        self.x + self.width - 1
    }

    pub fn top(&self) -> i32 {
        self.y
    }

    /// The last row inside the rectangle.
    pub fn bottom(&self) -> i32 {
        self.y + self.height - 1
    }
}

/// Why a frame could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameError {
    /// The pixel count is not `width * height`.
    SizeMismatch { expected: usize, actual: usize },
    /// A dimension is zero or too large to index with `i32`.
    BadDimensions,
    /// The subframe is not inside the frame.
    SubframeOutOfBounds,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SizeMismatch { expected, actual } => {
                write!(f, "frame has {actual} pixels, expected {expected}")
            }
            Self::BadDimensions => write!(f, "frame dimensions are zero or too large"),
            Self::SubframeOutOfBounds => write!(f, "subframe is not inside the frame"),
        }
    }
}

impl std::error::Error for FrameError {}

/// One 16-bit guide frame, in row order.
///
/// Pixel `(x, y)` is at `data[y * width + x]`. A star position of
/// `(3.0, 5.0)` is the centre of pixel `(3, 5)`.
#[derive(Clone, Debug)]
pub struct GuideFrame {
    width: usize,
    height: usize,
    data: Vec<u16>,
    subframe: Option<Rect>,
    /// The camera's black-level offset in ADU, removed before the
    /// saturation test.
    pub pedestal: u16,
    /// The camera's bit depth. It selects the flat-top saturation test.
    pub bits_per_pixel: u8,
}

impl GuideFrame {
    /// Builds a full frame with no pedestal and 16 bits per pixel.
    pub fn new(width: usize, height: usize, data: Vec<u16>) -> Result<Self, FrameError> {
        if width == 0 || height == 0 || width > i32::MAX as usize || height > i32::MAX as usize {
            return Err(FrameError::BadDimensions);
        }
        let expected = width.checked_mul(height).ok_or(FrameError::BadDimensions)?;
        if data.len() != expected {
            return Err(FrameError::SizeMismatch {
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            data,
            subframe: None,
            pedestal: 0,
            bits_per_pixel: 16,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn data(&self) -> &[u16] {
        &self.data
    }

    /// The pixels, to change in place.
    pub fn data_mut(&mut self) -> &mut [u16] {
        &mut self.data
    }

    /// The pixels, giving up the frame.
    pub fn into_data(self) -> Vec<u16> {
        self.data
    }

    /// The part of the frame that holds valid pixels: the subframe, or
    /// the whole frame.
    pub fn valid_rect(&self) -> Rect {
        self.subframe.unwrap_or(Rect {
            x: 0,
            y: 0,
            width: self.width as i32,
            height: self.height as i32,
        })
    }

    /// The part of the frame that holds valid pixels, if the camera read
    /// only part of it.
    pub fn subframe(&self) -> Option<Rect> {
        self.subframe
    }

    /// Marks the part of the frame that holds valid pixels. An empty
    /// rectangle means the whole frame.
    pub fn set_subframe(&mut self, subframe: Option<Rect>) -> Result<(), FrameError> {
        match subframe {
            Some(r) if !r.is_empty() => {
                if r.left() < 0
                    || r.top() < 0
                    || r.right() >= self.width as i32
                    || r.bottom() >= self.height as i32
                {
                    return Err(FrameError::SubframeOutOfBounds);
                }
                self.subframe = Some(r);
            }
            _ => self.subframe = None,
        }
        Ok(())
    }

    /// The pixel at `(x, y)`. The caller keeps both inside the frame.
    #[inline]
    pub(crate) fn px(&self, x: i32, y: i32) -> u16 {
        self.data[y as usize * self.width + x as usize]
    }
}
