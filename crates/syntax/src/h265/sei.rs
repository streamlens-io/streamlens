//! HEVC SEI message parsing (D.2 / Annex D).

use crate::bitread::{BitReader, FieldSink};
use crate::h265::sps::{HrdParams, Sps};
use crate::Error;

#[derive(Debug, Clone)]
pub enum SeiPayload {
    BufferingPeriod {
        bp_seq_parameter_set_id: u32,
        /// initial_cpb_removal_delay of the first CPB entry.
        initial_cpb_removal_delay: Option<u32>,
        initial_cpb_removal_offset: Option<u32>,
    },
    PicTiming {
        au_cpb_removal_delay_minus1: u32,
        pic_dpb_output_delay: u32,
        pic_struct: Option<u8>,
    },
    RecoveryPoint {
        recovery_poc_cnt: i32,
        exact_match_flag: bool,
        broken_link_flag: bool,
    },
    MasteringDisplayColourVolume {
        display_primaries: [[u16; 2]; 3],
        white_point: [u16; 2],
        max_display_mastering_luminance: u32,
        min_display_mastering_luminance: u32,
    },
    ContentLightLevel {
        max_content_light_level: u16,
        max_pic_average_light_level: u16,
    },
    Other {
        payload_type: u32,
        size: u32,
    },
}

#[derive(Debug, Clone)]
pub struct SeiMessage {
    pub payload_type: u32,
    pub payload: SeiPayload,
}

impl SeiMessage {
    pub fn type_name(&self) -> &'static str {
        match self.payload_type {
            0 => "buffering_period",
            1 => "pic_timing",
            6 => "recovery_point",
            129 => "active_parameter_sets",
            137 => "mastering_display_colour_volume",
            144 => "content_light_level_info",
            _ => "sei_payload",
        }
    }
}

pub fn parse_sei<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    sps: Option<&Sps>,
) -> Result<Vec<SeiMessage>, Error> {
    let mut messages = Vec::new();
    while r.more_rbsp_data() {
        let msg = r.group("sei_message", |r| {
            let payload_type = sei_value(r, "last_payload_type_byte")?;
            let payload_size = sei_value(r, "last_payload_size_byte")?;
            r.derived("payloadType", payload_type);
            r.derived("payloadSize", payload_size);
            let start_bit = r.bit_pos();
            let payload = parse_payload(r, payload_type, payload_size, sps)?;
            finish_payload(
                r,
                start_bit,
                payload_size,
                "payload_bit_equal_to_one",
                "payload_bit_equal_to_zero",
            )?;
            Ok(SeiMessage {
                payload_type,
                payload,
            })
        })?;
        messages.push(msg);
    }
    Ok(messages)
}

/// payloadType / payloadSize: `ff_byte`s of 0xFF, then the last byte.
fn sei_value<S: FieldSink>(r: &mut BitReader<'_, S>, last: &str) -> Result<u32, Error> {
    let mut v = 0u32;
    while r.peek(8)? == 0xFF {
        r.u(8, "ff_byte")?;
        v += 255;
    }
    Ok(v + r.u(8, last)? as u32)
}

/// The end of `sei_payload()`: alignment bits when the payload stops mid
/// byte, then whatever of the declared size was not parsed (extension
/// data of a newer spec version).
fn finish_payload<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    start_bit: usize,
    payload_size: u32,
    one: &str,
    zero: &str,
) -> Result<(), Error> {
    let end = start_bit + payload_size as usize * 8;
    if r.bit_pos() < end && !r.bit_pos().is_multiple_of(8) {
        r.u(1, one)?;
        while !r.bit_pos().is_multiple_of(8) {
            r.u(1, zero)?;
        }
    }
    if r.bit_pos() < end {
        r.u_skip(end - r.bit_pos())?;
    }
    Ok(())
}

fn hrd(sps: Option<&Sps>) -> Option<&HrdParams> {
    sps?.vui.as_ref()?.hrd.as_ref()
}

fn parse_payload<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    payload_type: u32,
    payload_size: u32,
    sps: Option<&Sps>,
) -> Result<SeiPayload, Error> {
    match payload_type {
        // buffering_period (D.2.2)
        0 => {
            let bp_seq_parameter_set_id = r.ue("bp_seq_parameter_set_id")?;
            let mut initial_cpb_removal_delay = None;
            let mut initial_cpb_removal_offset = None;
            if let Some(h) = hrd(sps) {
                let len = h.initial_cpb_removal_delay_length;
                initial_cpb_removal_delay = Some(r.u(len, "nal_initial_cpb_removal_delay")? as u32);
                initial_cpb_removal_offset =
                    Some(r.u(len, "nal_initial_cpb_removal_offset")? as u32);
            }
            Ok(SeiPayload::BufferingPeriod {
                bp_seq_parameter_set_id,
                initial_cpb_removal_delay,
                initial_cpb_removal_offset,
            })
        }
        // pic_timing (D.2.3)
        1 => {
            let h = hrd(sps);
            let au_len = h.map(|h| h.au_cpb_removal_delay_length).unwrap_or(24);
            let out_len = h.map(|h| h.dpb_output_delay_length).unwrap_or(24);
            let au_cpb_removal_delay_minus1 = r.u(au_len, "au_cpb_removal_delay_minus1")? as u32;
            let pic_dpb_output_delay = r.u(out_len, "pic_dpb_output_delay")? as u32;
            let pic_struct = match sps.and_then(|s| s.vui.as_ref()) {
                Some(v) if v.frame_field_info_present_flag => Some(r.u(4, "pic_struct")? as u8),
                _ => None,
            };
            Ok(SeiPayload::PicTiming {
                au_cpb_removal_delay_minus1,
                pic_dpb_output_delay,
                pic_struct,
            })
        }
        // recovery_point (D.2.8)
        6 => {
            let recovery_poc_cnt = r.se("recovery_poc_cnt")?;
            let exact_match_flag = r.flag("exact_match_flag")?;
            let broken_link_flag = r.flag("broken_link_flag")?;
            Ok(SeiPayload::RecoveryPoint {
                recovery_poc_cnt,
                exact_match_flag,
                broken_link_flag,
            })
        }
        // mastering_display_colour_volume (D.2.28 / SMPTE ST 2086)
        137 => {
            let mut display_primaries = [[0u16; 2]; 3];
            for p in &mut display_primaries {
                p[0] = r.u(16, "display_primaries_x")? as u16;
                p[1] = r.u(16, "display_primaries_y")? as u16;
            }
            let white_point = [
                r.u(16, "white_point_x")? as u16,
                r.u(16, "white_point_y")? as u16,
            ];
            let max_display_mastering_luminance =
                r.u(32, "max_display_mastering_luminance")? as u32;
            let min_display_mastering_luminance =
                r.u(32, "min_display_mastering_luminance")? as u32;
            Ok(SeiPayload::MasteringDisplayColourVolume {
                display_primaries,
                white_point,
                max_display_mastering_luminance,
                min_display_mastering_luminance,
            })
        }
        // content_light_level_info (D.2.35)
        144 => {
            let max_content_light_level = r.u(16, "max_content_light_level")? as u16;
            let max_pic_average_light_level = r.u(16, "max_pic_average_light_level")? as u16;
            Ok(SeiPayload::ContentLightLevel {
                max_content_light_level,
                max_pic_average_light_level,
            })
        }
        _ => {
            r.bytes(payload_size as usize, "payload_byte")?;
            Ok(SeiPayload::Other {
                payload_type,
                size: payload_size,
            })
        }
    }
}
