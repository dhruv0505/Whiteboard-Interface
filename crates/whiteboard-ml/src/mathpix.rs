//! Mathpix [v3/strokes](https://docs.mathpix.com/#process-strokes) integration.
//!
//! Converts raw vector [`Stroke`]s into the `{x: [[...]], y: [[...]]}` array
//! format Mathpix expects, POSTs them, and returns the recognized LaTeX. The
//! call is **blocking**; callers should run it on a background thread so the UI
//! stays responsive (see the desktop frontend's recognition worker).
//!
//! This module is gated behind the `mathpix` cargo feature so GUI-free / wasm32
//! builds that can't link a native HTTP stack can opt out.

use whiteboard_core::stroke::Stroke;

/// Mathpix API credentials. Get these from the Mathpix dashboard.
#[derive(Clone, Debug)]
pub struct MathpixCredentials {
    pub app_id: String,
    pub app_key: String,
}

impl MathpixCredentials {
    /// Load credentials from the `MATHPIX_APP_ID` and `MATHPIX_APP_KEY`
    /// environment variables. Returns `None` if either is unset.
    pub fn from_env() -> Option<Self> {
        let app_id = std::env::var("MATHPIX_APP_ID").ok()?;
        let app_key = std::env::var("MATHPIX_APP_KEY").ok()?;
        if app_id.is_empty() || app_key.is_empty() {
            return None;
        }
        Some(Self { app_id, app_key })
    }
}

/// Why a recognition attempt failed.
#[derive(Debug)]
pub enum MathpixError {
    /// No strokes had usable points.
    Empty,
    /// The HTTP request itself failed (network, TLS, timeout, …).
    Http(String),
    /// Mathpix returned an `error` field in the response body.
    Api(String),
    /// The response had no recognizable text/latex field.
    NoResult,
}

impl std::fmt::Display for MathpixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MathpixError::Empty => write!(f, "no strokes to recognize"),
            MathpixError::Http(e) => write!(f, "request failed: {e}"),
            MathpixError::Api(e) => write!(f, "mathpix error: {e}"),
            MathpixError::NoResult => write!(f, "no result returned"),
        }
    }
}

impl std::error::Error for MathpixError {}

/// A successful recognition: the LaTeX body plus, when available, a rendered
/// SVG of the typeset math (resolution-independent, suitable for caching).
#[derive(Clone, Debug)]
pub struct MathpixResult {
    /// LaTeX body with surrounding `\( \)` / `$` math delimiters stripped.
    pub latex: String,
    /// Rendered SVG of the math, if Mathpix returned one.
    pub svg: Option<String>,
    /// Overall recognition confidence in `0.0..=1.0`. `None` if not reported;
    /// callers treat that as "trust it" (no confidence-based rejection).
    pub confidence: Option<f32>,
}

/// Recognize a set of strokes via Mathpix v3/strokes (blocking).
///
/// Requests both the LaTeX and a rendered SVG (`data_options.include_svg`).
/// Coordinates are translated so the minimum x/y sits at a small positive
/// margin (Mathpix expects pixel-like, non-negative coordinates) while keeping
/// the original aspect ratio.
pub fn recognize_strokes(
    strokes: &[Stroke],
    creds: &MathpixCredentials,
) -> Result<MathpixResult, MathpixError> {
    // Translate so all coordinates are non-negative (origin + small margin).
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    for s in strokes {
        for p in &s.points {
            min_x = min_x.min(p.pos.x);
            min_y = min_y.min(p.pos.y);
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() {
        return Err(MathpixError::Empty);
    }
    const MARGIN: f32 = 10.0;

    let mut xs: Vec<Vec<i64>> = Vec::with_capacity(strokes.len());
    let mut ys: Vec<Vec<i64>> = Vec::with_capacity(strokes.len());
    for s in strokes {
        if s.points.is_empty() {
            continue;
        }
        let mut sx = Vec::with_capacity(s.points.len());
        let mut sy = Vec::with_capacity(s.points.len());
        for p in &s.points {
            sx.push((p.pos.x - min_x + MARGIN).round() as i64);
            sy.push((p.pos.y - min_y + MARGIN).round() as i64);
        }
        xs.push(sx);
        ys.push(sy);
    }
    if xs.is_empty() {
        return Err(MathpixError::Empty);
    }

    let body = serde_json::json!({
        "strokes": { "strokes": { "x": xs, "y": ys } },
        // Ask for the LaTeX and a rendered SVG of the typeset math.
        "formats": ["latex_styled", "data"],
        "data_options": { "include_svg": true }
    });

    let client = reqwest::blocking::Client::new();
    let resp = client
        .post("https://api.mathpix.com/v3/strokes")
        .header("app_id", &creds.app_id)
        .header("app_key", &creds.app_key)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()
        .map_err(|e| MathpixError::Http(e.to_string()))?;

    let json: serde_json::Value = resp
        .json()
        .map_err(|e| MathpixError::Http(e.to_string()))?;

    if let Some(err) = json.get("error").and_then(|v| v.as_str()) {
        if !err.is_empty() {
            return Err(MathpixError::Api(err.to_string()));
        }
    }

    let latex = json
        .get("latex_styled")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("text").and_then(|v| v.as_str()))
        .ok_or(MathpixError::NoResult)?;

    // The SVG render arrives in the `data` array as a `{type:"svg", value:...}`.
    let svg = json
        .get("data")
        .and_then(|d| d.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                if item.get("type").and_then(|t| t.as_str()) == Some("svg") {
                    item.get("value").and_then(|v| v.as_str()).map(String::from)
                } else {
                    None
                }
            })
        });

    let confidence = json
        .get("confidence")
        .and_then(|v| v.as_f64())
        .map(|c| c as f32);

    Ok(MathpixResult {
        latex: strip_math_delimiters(latex),
        svg,
        confidence,
    })
}

/// Strip surrounding `\( \)`, `\[ \]` or `$...$` math delimiters Mathpix wraps
/// around inline results, leaving just the LaTeX body for display.
fn strip_math_delimiters(s: &str) -> String {
    let t = s.trim();
    let t = t
        .strip_prefix("\\(")
        .and_then(|r| r.strip_suffix("\\)"))
        .or_else(|| t.strip_prefix("\\[").and_then(|r| r.strip_suffix("\\]")))
        .or_else(|| t.strip_prefix('$').and_then(|r| r.strip_suffix('$')))
        .unwrap_or(t);
    t.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_inline_delimiters() {
        assert_eq!(strip_math_delimiters("\\( x^2 \\)"), "x^2");
        assert_eq!(strip_math_delimiters("$a+b$"), "a+b");
        assert_eq!(strip_math_delimiters("\\[ y \\]"), "y");
        assert_eq!(strip_math_delimiters("plain"), "plain");
    }
}
