//! SEI payloads with the same syntax in H.264 and H.265 (Annex D of both):
//! user data, HDR colour volume and transfer characteristics. Registered
//! T.35 payloads are decoded where their layout is public (ATSC A/53
//! captions and AFD, SMPTE ST 2094-40 / HDR10+), following FFmpeg's
//! readers (`h2645_sei.c`, `atsc_a53.c`, `hdr_dynamic_metadata.c`).

use crate::bitread::{BitReader, FieldSink};
use crate::Error;

/// user_data_unregistered (D.1.7 / D.2.7).
pub(crate) fn user_data_unregistered<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    size: u32,
) -> Result<(), Error> {
    if size < 16 {
        return Ok(());
    }
    let uuid = r.bytes(16, "uuid_iso_iec_11578")?;
    if S::RECORDS {
        r.derived("uuid", format_uuid(&uuid));
    }
    let payload = r.bytes(size as usize - 16, "user_data_payload_byte")?;
    if S::RECORDS {
        if let Some(text) = printable_text(&payload) {
            r.derived("text", text);
        }
    }
    Ok(())
}

/// user_data_registered_itu_t_t35 (D.1.6 / D.2.6).
pub(crate) fn user_data_registered_itu_t_t35<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    size: u32,
) -> Result<(), Error> {
    let start = r.bit_pos();
    let end = start + size as usize * 8;
    let left = |r: &BitReader<'_, S>| end.saturating_sub(r.bit_pos()) / 8;
    if size == 0 {
        return Ok(());
    }
    let country = r.u(8, "itu_t_t35_country_code")?;
    if country == 0xFF && left(r) > 0 {
        r.u(8, "itu_t_t35_country_code_extension_byte")?;
    }
    // United States (T.35 Annex A); provider codes per the T.35 register.
    if country == 0xB5 && left(r) >= 2 {
        match r.u(16, "itu_t_t35_provider_code")? {
            // ATSC: A/53 Part 4 user data.
            0x0031 if left(r) >= 4 => match r.u(32, "user_identifier")? {
                0x4741_3934 => atsc_cc_data(r, left(r))?,    // "GA94"
                0x4454_4731 if left(r) >= 1 => afd_data(r)?, // "DTG1"
                _ => {}
            },
            // Samsung: SMPTE ST 2094-40 (HDR10+), ATSC A/341.
            0x003C if left(r) >= 3 => {
                let code = r.u(16, "itu_t_t35_terminal_provider_oriented_code")?;
                let app = r.u(8, "application_identifier")?;
                if code == 0x0001 && app == 4 {
                    st2094_40(r, end)?;
                }
            }
            _ => {}
        }
    }
    // Byte-align after a bit-level payload, then the rest as bytes.
    while !r.bit_pos().is_multiple_of(8) && r.bit_pos() < end {
        r.u(1, "reserved_bit")?;
    }
    if left(r) > 0 {
        r.bytes(left(r), "itu_t_t35_payload_byte")?;
    }
    Ok(())
}

/// ATSC A/53 Part 4 user data with `cc_data()` (CTA-708).
fn atsc_cc_data<S: FieldSink>(r: &mut BitReader<'_, S>, left: usize) -> Result<(), Error> {
    if left < 3 {
        return Ok(());
    }
    if r.u(8, "user_data_type_code")? != 0x03 {
        return Ok(());
    }
    r.group("cc_data", |r| {
        r.flag("process_em_data_flag")?;
        r.flag("process_cc_data_flag")?;
        r.flag("additional_data_flag")?;
        let cc_count = r.u(5, "cc_count")? as usize;
        r.u(8, "em_data")?;
        // Three bytes per construct plus the closing marker byte.
        if (cc_count + 1) * 3 > left {
            return Ok(());
        }
        let mut text = String::new();
        for _ in 0..cc_count {
            r.u(5, "marker_bits")?;
            let valid = r.flag("cc_valid")?;
            let cc_type = r.u(2, "cc_type")?;
            let pair = [r.u(8, "cc_data_1")? as u8, r.u(8, "cc_data_2")? as u8];
            // CEA-608 field 1 bytes: 7 bits plus odd parity.
            if valid && cc_type == 0 {
                text.extend(
                    pair.iter()
                        .map(|b| (b & 0x7F) as char)
                        .filter(|c| (' '..='~').contains(c)),
                );
            }
        }
        r.u(8, "marker_bits")?;
        if S::RECORDS && !text.is_empty() {
            r.derived("cea608_field1_text", text);
        }
        Ok(())
    })
}

/// Active Format Description (`afd_data()`, A/53 Part 4).
fn afd_data<S: FieldSink>(r: &mut BitReader<'_, S>) -> Result<(), Error> {
    r.group("afd_data", |r| {
        r.flag("zero_bit")?;
        let flag = r.flag("active_format_flag")?;
        r.u(6, "reserved")?;
        if flag {
            r.u(4, "reserved")?;
            r.u(4, "active_format")?;
        }
        Ok(())
    })
}

/// SMPTE ST 2094-40 application 4 dynamic metadata (HDR10+). Reads only
/// within the payload (`end`, in bits).
fn st2094_40<S: FieldSink>(r: &mut BitReader<'_, S>, end: usize) -> Result<(), Error> {
    let fits = |r: &BitReader<'_, S>, bits: usize| r.bit_pos() + bits <= end;
    r.group("st2094_40", |r| {
        if !fits(r, 10) {
            return Ok(());
        }
        r.u(8, "application_version")?;
        let num_windows = r.u(2, "num_windows")? as usize;
        if !(1..=3).contains(&num_windows) || !fits(r, (19 * 8 + 1) * (num_windows - 1)) {
            return Ok(());
        }
        for _ in 1..num_windows {
            for f in [
                "window_upper_left_corner_x",
                "window_upper_left_corner_y",
                "window_lower_right_corner_x",
                "window_lower_right_corner_y",
                "center_of_ellipse_x",
                "center_of_ellipse_y",
            ] {
                r.u(16, f)?;
            }
            r.u(8, "rotation_angle")?;
            r.u(16, "semimajor_axis_internal_ellipse")?;
            r.u(16, "semimajor_axis_external_ellipse")?;
            r.u(16, "semiminor_axis_external_ellipse")?;
            r.flag("overlap_process_option")?;
        }
        if !fits(r, 28) {
            return Ok(());
        }
        r.u(27, "targeted_system_display_maximum_luminance")?;
        if r.flag("targeted_system_display_actual_peak_luminance_flag")?
            && !peak_luminance(r, end, "targeted_system_display_actual_peak_luminance")?
        {
            return Ok(());
        }
        for _ in 0..num_windows {
            if !fits(r, 3 * 17 + 17 + 4) {
                return Ok(());
            }
            for _ in 0..3 {
                r.u(17, "maxscl")?;
            }
            r.u(17, "average_maxrgb")?;
            let n = r.u(4, "num_distribution_maxrgb_percentiles")? as usize;
            if !fits(r, n * 24 + 10) {
                return Ok(());
            }
            for _ in 0..n {
                r.u(7, "distribution_maxrgb_percentages")?;
                r.u(17, "distribution_maxrgb_percentiles")?;
            }
            r.u(10, "fraction_bright_pixels")?;
        }
        if !fits(r, 1) {
            return Ok(());
        }
        if r.flag("mastering_display_actual_peak_luminance_flag")?
            && !peak_luminance(r, end, "mastering_display_actual_peak_luminance")?
        {
            return Ok(());
        }
        for _ in 0..num_windows {
            if !fits(r, 1) {
                return Ok(());
            }
            if r.flag("tone_mapping_flag")? {
                if !fits(r, 28) {
                    return Ok(());
                }
                r.u(12, "knee_point_x")?;
                r.u(12, "knee_point_y")?;
                let n = r.u(4, "num_bezier_curve_anchors")? as usize;
                if !fits(r, n * 10) {
                    return Ok(());
                }
                for _ in 0..n {
                    r.u(10, "bezier_curve_anchors")?;
                }
            }
            if !fits(r, 1) {
                return Ok(());
            }
            if r.flag("color_saturation_mapping_flag")? {
                if !fits(r, 6) {
                    return Ok(());
                }
                r.u(6, "color_saturation_weight")?;
            }
        }
        Ok(())
    })
}

/// A rows × cols grid of 4-bit peak luminances. False when it does not fit.
fn peak_luminance<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    end: usize,
    name: &str,
) -> Result<bool, Error> {
    if r.bit_pos() + 10 > end {
        return Ok(false);
    }
    let rows = r.u(5, &format!("num_rows_{name}"))? as usize;
    let cols = r.u(5, &format!("num_cols_{name}"))? as usize;
    if !(2..=25).contains(&rows) || !(2..=25).contains(&cols) || r.bit_pos() + rows * cols * 4 > end
    {
        return Ok(false);
    }
    for _ in 0..rows * cols {
        r.u(4, name)?;
    }
    Ok(true)
}

/// frame_packing_arrangement (H.264 D.1.26, H.265 D.2.16): H.264 ends with
/// a repetition period and an extension flag, H.265 with a persistence
/// flag and `upsampled_aspect_ratio_flag`.
pub(crate) fn frame_packing_arrangement<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    h265: bool,
) -> Result<(), Error> {
    r.ue("frame_packing_arrangement_id")?;
    if !r.flag("frame_packing_arrangement_cancel_flag")? {
        let arrangement = r.u(7, "frame_packing_arrangement_type")?;
        let quincunx = r.flag("quincunx_sampling_flag")?;
        r.u(6, "content_interpretation_type")?;
        for f in [
            "spatial_flipping_flag",
            "frame0_flipped_flag",
            "field_views_flag",
            "current_frame_is_frame0_flag",
            "frame0_self_contained_flag",
            "frame1_self_contained_flag",
        ] {
            r.flag(f)?;
        }
        if !quincunx && arrangement != 5 {
            for f in [
                "frame0_grid_position_x",
                "frame0_grid_position_y",
                "frame1_grid_position_x",
                "frame1_grid_position_y",
            ] {
                r.u(4, f)?;
            }
        }
        r.u(8, "frame_packing_arrangement_reserved_byte")?;
        if h265 {
            r.flag("frame_packing_arrangement_persistence_flag")?;
        } else {
            r.ue("frame_packing_arrangement_repetition_period")?;
        }
    }
    if h265 {
        r.flag("upsampled_aspect_ratio_flag")?;
    } else {
        r.flag("frame_packing_arrangement_extension_flag")?;
    }
    Ok(())
}

/// mastering_display_colour_volume (D.1.29 / D.2.28).
pub(crate) fn mastering_display_colour_volume<S: FieldSink>(
    r: &mut BitReader<'_, S>,
) -> Result<(), Error> {
    for _ in 0..3 {
        r.u(16, "display_primaries_x")?;
        r.u(16, "display_primaries_y")?;
    }
    r.u(16, "white_point_x")?;
    r.u(16, "white_point_y")?;
    r.u(32, "max_display_mastering_luminance")?;
    r.u(32, "min_display_mastering_luminance")?;
    Ok(())
}

/// content_light_level_info (D.1.31 / D.2.35).
pub(crate) fn content_light_level_info<S: FieldSink>(
    r: &mut BitReader<'_, S>,
) -> Result<(), Error> {
    r.u(16, "max_content_light_level")?;
    r.u(16, "max_pic_average_light_level")?;
    Ok(())
}

/// alternative_transfer_characteristics (D.1.32 / D.2.38).
pub(crate) fn alternative_transfer_characteristics<S: FieldSink>(
    r: &mut BitReader<'_, S>,
) -> Result<(), Error> {
    r.u(8, "preferred_transfer_characteristics")?;
    Ok(())
}

/// `8-4-4-4-12` hex form of a 16-byte UUID.
pub(crate) fn format_uuid(b: &[u8]) -> String {
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// The payload as text when it reads as text: at least 4 bytes, all
/// printable ASCII or whitespace (a trailing NUL allowed), like x264's
/// settings string.
fn printable_text(b: &[u8]) -> Option<String> {
    let b = b.strip_suffix(&[0]).unwrap_or(b);
    (b.len() >= 4
        && b.iter()
            .all(|&c| (0x20..0x7F).contains(&c) || c == b'\n' || c == b'\t'))
    .then(|| String::from_utf8_lossy(b).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_and_text() {
        let b: Vec<u8> = (0..16).collect();
        assert_eq!(format_uuid(&b), "00010203-0405-0607-0809-0a0b0c0d0e0f");
        assert_eq!(
            printable_text(b"x264 - core\0").as_deref(),
            Some("x264 - core")
        );
        assert_eq!(printable_text(&[0x37, 0x93, 0x9e, 0x60]), None);
        assert_eq!(printable_text(b"abc"), None);
    }
}
