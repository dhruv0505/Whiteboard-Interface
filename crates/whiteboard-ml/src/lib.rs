//! # whiteboard-ml (stub)
//!
//! Placeholder for on-device recognition (handwriting, math, shapes, diagrams)
//! and document understanding. **Nothing here runs a model yet.**
//!
//! The key architectural commitment it encodes: recognition consumes the raw
//! **vector stroke data** directly (`&[Stroke]`), never a rasterized image.
//! Because [`whiteboard_core::stroke::Stroke`] stores every sampled point and
//! pressure, future ONNX/local-inference engines have everything they need.
//! Background inference will run off the hot path and feed results back as
//! annotation nodes in the scene graph.

use whiteboard_core::stroke::Stroke;

pub mod clusters;
pub mod edit;
pub mod equals;
pub mod fraction;
pub mod lines;
#[cfg(feature = "mathpix")]
pub mod mathpix;

pub use clusters::{strokes_close, StrokeClusters};
pub use edit::{edit_begins_append, edit_continues, EditConfig};
pub use equals::{detect_equals, detect_equals_pair, ContentBox, EqualsConfig, EqualsMatch};
pub use fraction::{fraction_members, is_fraction_bar, FractionConfig};
pub use lines::{is_new_line, LineConfig};
#[cfg(feature = "mathpix")]
pub use mathpix::{recognize_strokes, MathpixCredentials, MathpixError, MathpixResult};

/// The result of a recognition pass.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecognitionResult {
    /// Recognized text, if the recognizer produced any.
    pub text: Option<String>,
    /// Confidence in `0.0..=1.0`, if available.
    pub confidence: Option<f32>,
}

/// Interface implemented by recognition engines.
///
/// Takes raw strokes and returns a [`RecognitionResult`]. Concrete
/// implementations (e.g. an ONNX-backed handwriting recognizer) will be added
/// later behind this trait so the rest of the system stays decoupled.
pub trait Recognizer {
    /// Recognize content from the given strokes.
    fn recognize(&self, strokes: &[Stroke]) -> RecognitionResult;
}

/// A no-op recognizer used as a placeholder and for tests. Always returns an
/// empty result.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullRecognizer;

impl Recognizer for NullRecognizer {
    fn recognize(&self, _strokes: &[Stroke]) -> RecognitionResult {
        RecognitionResult::default()
    }
}
