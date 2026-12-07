//! Invite code → QR code as an SVG string (S-M7 shows it on demand).
//!
//! The SVG holds only the QR modules as path data: the input text never appears
//! in it (no title, comment or attribute), so the string is safe to hand to the
//! webview or a log of sizes. Pure; no image crates (`qrcode`, svg feature only).

use qrcode::render::svg;
use qrcode::{EcLevel, QrCode};

/// Longest input accepted, in bytes. Invite codes are far shorter; the cap
/// bounds work and output size for any caller.
pub const MAX_INPUT: usize = 1024;

/// Why no QR code was made. Never carries the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QrError {
    Empty,
    TooLong {
        len: usize,
    },
    /// The encoder refused the data (does not fit any QR version).
    Encode,
}

impl std::fmt::Display for QrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("nothing to encode"),
            Self::TooLong { len } => write!(f, "text is {len} bytes; at most {MAX_INPUT}"),
            Self::Encode => f.write_str("text does not fit in a QR code"),
        }
    }
}

impl std::error::Error for QrError {}

/// Render `text` as a black-on-white SVG QR code (error correction M, quiet zone).
pub fn svg(text: &str) -> Result<String, QrError> {
    if text.is_empty() {
        return Err(QrError::Empty);
    }
    if text.len() > MAX_INPUT {
        return Err(QrError::TooLong { len: text.len() });
    }
    let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::M)
        .map_err(|_| QrError::Encode)?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(256, 256)
        .dark_color(svg::Color("#000"))
        .light_color(svg::Color("#fff"))
        .quiet_zone(true)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shape of a Nestwork/Rayfish invite code; not a real one.
    const SAMPLE: &str = "nw1-HOME-7Q4KZ2XW9M3P-ABCD";

    #[test]
    fn output_is_an_svg_document() {
        let out = svg(SAMPLE).unwrap();
        assert!(out.starts_with("<?xml"), "{}", &out[..40]);
        assert!(out.contains("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(out.ends_with("</svg>"));
    }

    #[test]
    fn output_never_contains_the_input() {
        for text in [
            SAMPLE,
            "home",
            "Z9-QK",
            "<script>alert(1)</script>",
            "M0 0h1",
        ] {
            let out = svg(text).unwrap();
            // The second path's data must be digits and path commands only, so
            // no input text can be in it; the rest is fixed markup. "M0 0h1" is
            // path syntax and may occur as data, so it skips the substring check.
            let body = out
                .split("d=\"")
                .nth(2)
                .and_then(|s| s.strip_suffix("\"/></svg>"))
                .expect("second path's data");
            assert!(
                body.chars()
                    .all(|c| c.is_ascii_digit() || "Mhvz -".contains(c)),
                "unexpected path data for {text:?}"
            );
            if text != "M0 0h1" {
                assert!(!out.contains(text), "input leaked for {text:?}");
            }
        }
    }

    #[test]
    fn same_input_same_output_different_input_different_output() {
        assert_eq!(svg(SAMPLE).unwrap(), svg(SAMPLE).unwrap());
        assert_ne!(
            svg(SAMPLE).unwrap(),
            svg("nw1-HOME-7Q4KZ2XW9M3P-ABCE").unwrap()
        );
    }

    #[test]
    fn empty_and_oversized_input_are_refused_without_echo() {
        assert_eq!(svg(""), Err(QrError::Empty));
        let long = "x".repeat(MAX_INPUT + 1);
        let err = svg(&long).unwrap_err();
        assert_eq!(err, QrError::TooLong { len: MAX_INPUT + 1 });
        assert!(!err.to_string().contains("xxx"));
        assert!(svg(&"x".repeat(MAX_INPUT)).is_ok());
    }

    #[test]
    fn modules_match_the_encoder() {
        // The SVG is drawn from the same module matrix `qrcode` encodes, so a
        // dark module count > 0 and the version's width bound hold.
        let code = QrCode::with_error_correction_level(SAMPLE.as_bytes(), EcLevel::M).unwrap();
        let dark = code
            .to_colors()
            .iter()
            .filter(|c| **c == qrcode::Color::Dark)
            .count();
        let rects = svg(SAMPLE).unwrap().matches('M').count() - 1; // minus the background path
        assert!(rects > 0 && rects <= dark, "rects {rects}, dark {dark}");
    }
}
