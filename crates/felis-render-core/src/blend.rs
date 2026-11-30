//! How a coverage mask is weighted when it blends in linear space: the
//! remap of `docs/explanation/rendering/pipeline.md` "Text weight under
//! linear blending", and which lane of a four-lane glyph a foreground
//! reads. This is the reference the GPU shader mirrors.

#[cfg(feature = "glyphs")]
use felis_shaping::DILATION_THRESHOLDS;

#[cfg(feature = "glyphs")]
use crate::contrast::relative_luminance;
use crate::palette::{linear_to_srgb, srgb_to_linear};

/// Closer than this, the remap divides by a near-zero span and is
/// skipped; the two colors are then indistinguishable anyway.
pub const MIN_LUMINANCE_SPAN: f32 = 0.001;

/// The coverage at which a linear-space blend of a color of relative
/// luminance `fg_luminance` over one of `bg_luminance` reaches the
/// luminance an sRGB-space blend at `coverage` reaches. All three are
/// in `0.0..=1.0`; the result is too.
#[must_use]
pub fn linear_corrected_coverage(coverage: f32, fg_luminance: f32, bg_luminance: f32) -> f32 {
    let span = fg_luminance - bg_luminance;
    if span.abs() <= MIN_LUMINANCE_SPAN {
        return coverage;
    }
    let (fg, bg) = (linear_to_srgb(fg_luminance), linear_to_srgb(bg_luminance));
    let blended = srgb_to_linear((fg - bg).mul_add(coverage, bg));
    ((blended - bg_luminance) / span).clamp(0.0, 1.0)
}

/// The weights a foreground of linear RGB `fg` gives the lanes of a
/// four-lane glyph (`felis_shaping::GlyphPixels::Lanes`): the lane of
/// the dilation level macOS font smoothing gives that fill, and for
/// level 3, which has no lane, the mean of the lanes either side.
#[cfg(feature = "glyphs")]
#[must_use]
pub fn dilation_lane_weights(fg: [f32; 3]) -> [f32; 4] {
    let gray = linear_to_srgb(relative_luminance([fg[0], fg[1], fg[2], 1.0]));
    match DILATION_THRESHOLDS.iter().filter(|&&t| gray >= t).count() {
        0 => [1.0, 0.0, 0.0, 0.0],
        1 => [0.0, 1.0, 0.0, 0.0],
        2 => [0.0, 0.0, 1.0, 0.0],
        3 => [0.0, 0.0, 0.5, 0.5],
        _ => [0.0, 0.0, 0.0, 1.0],
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::float_cmp,
        reason = "the passthrough returns its input bit for bit"
    )]

    use proptest::prelude::*;

    use super::*;

    /// The remap divides by the luminance span, so its f32 rounding grows
    /// as the span shrinks: a fixed slack is either too loose for far-apart
    /// colors or too tight near [`MIN_LUMINANCE_SPAN`].
    fn rounding_slack(fg: f32, bg: f32) -> f32 {
        8.0 * f32::EPSILON / (fg - bg).abs()
    }

    fn distinct_pair() -> impl Strategy<Value = (f32, f32)> {
        (0.0f32..=1.0, 0.0f32..=1.0).prop_filter("luminances the remap applies to", |(fg, bg)| {
            (fg - bg).abs() > MIN_LUMINANCE_SPAN
        })
    }

    proptest! {
        /// No ink stays no ink and full ink stays full ink.
        #[test]
        fn empty_and_full_coverage_are_fixed_points((fg, bg) in distinct_pair()) {
            let slack = rounding_slack(fg, bg);
            prop_assert!(linear_corrected_coverage(0.0, fg, bg) <= slack);
            prop_assert!(linear_corrected_coverage(1.0, fg, bg) >= 1.0 - slack);
        }

        /// More ink in the mask never paints less.
        #[test]
        fn the_remap_is_monotonic_in_coverage(
            (fg, bg) in distinct_pair(),
            a in 0.0f32..=1.0,
            b in 0.0f32..=1.0,
        ) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            prop_assert!(
                linear_corrected_coverage(lo, fg, bg)
                    <= linear_corrected_coverage(hi, fg, bg) + rounding_slack(fg, bg)
            );
        }

        /// Colors of (nearly) equal luminance keep the mask as it is.
        #[test]
        fn equal_luminances_pass_coverage_through(
            l in 0.0f32..=1.0,
            delta in -MIN_LUMINANCE_SPAN..=MIN_LUMINANCE_SPAN,
            a in 0.0f32..=1.0,
        ) {
            let other = (l + delta).clamp(0.0, 1.0);
            prop_assert_eq!(linear_corrected_coverage(a, l, other), a);
        }

        /// For gray on gray, luminance is every channel, so blending the
        /// linear colors at the remapped coverage paints exactly what
        /// blending their sRGB encodings at the mask's coverage paints.
        #[test]
        fn gray_on_gray_matches_srgb_space_blending(
            (fg, bg) in distinct_pair(),
            a in 0.0f32..=1.0,
        ) {
            let painted = (fg - bg).mul_add(linear_corrected_coverage(a, fg, bg), bg);
            let srgb_blend = srgb_to_linear(
                (linear_to_srgb(fg) - linear_to_srgb(bg)).mul_add(a, linear_to_srgb(bg)),
            );
            prop_assert!((painted - srgb_blend).abs() < 1e-4, "{painted} vs {srgb_blend}");
        }

        /// Light text on a dark ground loses edge weight, dark text on a
        /// light ground gains it: the two directions linear blending
        /// errs in.
        #[test]
        fn the_remap_thins_light_on_dark_and_thickens_dark_on_light(
            (fg, bg) in distinct_pair(),
            a in 0.0f32..=1.0,
        ) {
            let corrected = linear_corrected_coverage(a, fg, bg);
            let slack = rounding_slack(fg, bg);
            if fg > bg {
                prop_assert!(corrected <= a + slack, "{corrected} > {a}");
            } else {
                prop_assert!(corrected >= a - slack, "{corrected} < {a}");
            }
        }
    }

    #[cfg(feature = "glyphs")]
    fn gray(encoded: f32) -> [f32; 3] {
        [srgb_to_linear(encoded); 3]
    }

    #[cfg(feature = "glyphs")]
    #[test]
    fn each_dilation_level_reads_its_lane() {
        let levels = [0.0, 0.5, 0.73, 0.88, 1.0].map(|g| dilation_lane_weights(gray(g)));
        assert_eq!(
            levels,
            [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.5, 0.5],
                [0.0, 0.0, 0.0, 1.0],
            ]
        );
    }

    /// A fill's gray is its relative luminance sRGB-encoded, so pure
    /// green (encoded luminance 0.86) is level 3 and pure red (0.50)
    /// level 1, where weighting the encoded components would put red in
    /// level 0.
    #[cfg(feature = "glyphs")]
    #[test]
    fn a_colored_fill_is_leveled_by_its_encoded_luminance() {
        assert_eq!(dilation_lane_weights([1.0, 0.0, 0.0]), [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(dilation_lane_weights([0.0, 1.0, 0.0]), [0.0, 0.0, 0.5, 0.5]);
        assert_eq!(dilation_lane_weights([0.0, 0.0, 1.0]), [1.0, 0.0, 0.0, 0.0]);
    }

    #[cfg(feature = "glyphs")]
    proptest! {
        #[test]
        fn lane_weights_sum_to_one(r in 0.0f32..=1.0, g in 0.0f32..=1.0, b in 0.0f32..=1.0) {
            let sum: f32 = dilation_lane_weights([r, g, b]).iter().sum();
            prop_assert!((sum - 1.0).abs() < f32::EPSILON);
        }
    }
}
