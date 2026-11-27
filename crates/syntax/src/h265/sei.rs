//! HEVC SEI message parsing (D.2 / Annex D).

use crate::bitread::{BitReader, FieldSink};
use crate::h265::sps::{HrdParams, Sps};
use crate::sei_common as common;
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
        /// Present when the HRD signals CPB/DPB delays.
        au_cpb_removal_delay_minus1: Option<u32>,
        pic_dpb_output_delay: Option<u32>,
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
            4 => "user_data_registered_itu_t_t35",
            5 => "user_data_unregistered",
            6 => "recovery_point",
            45 => "frame_packing_arrangement",
            129 => "active_parameter_sets",
            132 => "decoded_picture_hash",
            136 => "time_code",
            137 => "mastering_display_colour_volume",
            144 => "content_light_level_info",
            147 => "alternative_transfer_characteristics",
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

/// Buffering-period CPB field names, NAL then VCL HRD.
const BP_NAMES: [[&str; 4]; 2] = [
    [
        "nal_initial_cpb_removal_delay",
        "nal_initial_cpb_removal_offset",
        "nal_initial_alt_cpb_removal_delay",
        "nal_initial_alt_cpb_removal_offset",
    ],
    [
        "vcl_initial_cpb_removal_delay",
        "vcl_initial_cpb_removal_offset",
        "vcl_initial_alt_cpb_removal_delay",
        "vcl_initial_alt_cpb_removal_offset",
    ],
];

/// One clock timestamp of `time_code` (D.2.27), with the derived
/// `hh:mm:ss:ff`.
fn parse_time_code_timestamp<S: FieldSink>(r: &mut BitReader<'_, S>) -> Result<(), Error> {
    r.group("clock_timestamp", |r| {
        r.flag("units_field_based_flag")?;
        r.u(5, "counting_type")?;
        let full = r.flag("full_timestamp_flag")?;
        r.flag("discontinuity_flag")?;
        r.flag("cnt_dropped_flag")?;
        let n_frames = r.u(9, "n_frames")?;
        let (mut h, mut m, mut s) = (None, None, None);
        if full {
            s = Some(r.u(6, "seconds_value")?);
            m = Some(r.u(6, "minutes_value")?);
            h = Some(r.u(5, "hours_value")?);
        } else if r.flag("seconds_flag")? {
            s = Some(r.u(6, "seconds_value")?);
            if r.flag("minutes_flag")? {
                m = Some(r.u(6, "minutes_value")?);
                if r.flag("hours_flag")? {
                    h = Some(r.u(5, "hours_value")?);
                }
            }
        }
        let time_offset_length = r.u(5, "time_offset_length")? as u8;
        if time_offset_length > 0 {
            r.i(time_offset_length, "time_offset_value")?;
        }
        if S::RECORDS {
            let part = |v: Option<u64>| v.map_or("--".to_string(), |v| format!("{v:02}"));
            r.derived(
                "timecode",
                format!("{}:{}:{}:{n_frames:02}", part(h), part(m), part(s)),
            );
        }
        Ok(())
    })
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
    let other = || SeiPayload::Other {
        payload_type,
        size: payload_size,
    };
    match payload_type {
        // buffering_period (D.2.2)
        0 => {
            let bp_seq_parameter_set_id = r.ue("bp_seq_parameter_set_id")?;
            let mut first_cpb = None;
            if let Some(h) = hrd(sps) {
                let irap =
                    !h.sub_pic_hrd_params_present && r.flag("irap_cpb_params_present_flag")?;
                if irap {
                    r.u(h.au_cpb_removal_delay_length, "cpb_delay_offset")?;
                    r.u(h.dpb_output_delay_length, "dpb_delay_offset")?;
                }
                r.flag("concatenation_flag")?;
                r.u(
                    h.au_cpb_removal_delay_length,
                    "au_cpb_removal_delay_delta_minus1",
                )?;
                let len = h.initial_cpb_removal_delay_length;
                for (present, names) in [
                    (h.nal_hrd_parameters_present, BP_NAMES[0]),
                    (h.vcl_hrd_parameters_present, BP_NAMES[1]),
                ] {
                    if !present {
                        continue;
                    }
                    for _ in 0..h.cpb_cnt {
                        let delay = r.u(len, names[0])? as u32;
                        let offset = r.u(len, names[1])? as u32;
                        first_cpb.get_or_insert((delay, offset));
                        if h.sub_pic_hrd_params_present || irap {
                            r.u(len, names[2])?;
                            r.u(len, names[3])?;
                        }
                    }
                }
            }
            Ok(SeiPayload::BufferingPeriod {
                bp_seq_parameter_set_id,
                initial_cpb_removal_delay: first_cpb.map(|c| c.0),
                initial_cpb_removal_offset: first_cpb.map(|c| c.1),
            })
        }
        // pic_timing (D.2.3)
        1 => {
            let mut pic_struct = None;
            if sps
                .and_then(|s| s.vui.as_ref())
                .is_some_and(|v| v.frame_field_info_present_flag)
            {
                pic_struct = Some(r.u(4, "pic_struct")? as u8);
                r.u(2, "source_scan_type")?;
                r.flag("duplicate_flag")?;
            }
            // CpbDpbDelaysPresentFlag (E.3.2).
            let mut delays = None;
            if let Some(h) =
                hrd(sps).filter(|h| h.nal_hrd_parameters_present || h.vcl_hrd_parameters_present)
            {
                let au = r.u(h.au_cpb_removal_delay_length, "au_cpb_removal_delay_minus1")? as u32;
                let out = r.u(h.dpb_output_delay_length, "pic_dpb_output_delay")? as u32;
                delays = Some((au, out));
                if h.sub_pic_hrd_params_present {
                    r.u(h.dpb_output_delay_du_length, "pic_dpb_output_du_delay")?;
                }
                if h.sub_pic_hrd_params_present && h.sub_pic_cpb_params_in_pic_timing_sei {
                    let len = h.du_cpb_removal_delay_increment_length;
                    let n = r.ue("num_decoding_units_minus1")?;
                    let common_delay = r.flag("du_common_cpb_removal_delay_flag")?;
                    if common_delay {
                        r.u(len, "du_common_cpb_removal_delay_increment_minus1")?;
                    }
                    for i in 0..=n {
                        r.ue("num_nalus_in_du_minus1")?;
                        if !common_delay && i < n {
                            r.u(len, "du_cpb_removal_delay_increment_minus1")?;
                        }
                    }
                }
            }
            Ok(SeiPayload::PicTiming {
                au_cpb_removal_delay_minus1: delays.map(|d| d.0),
                pic_dpb_output_delay: delays.map(|d| d.1),
                pic_struct,
            })
        }
        4 => common::user_data_registered_itu_t_t35(r, payload_size).map(|_| other()),
        5 => common::user_data_unregistered(r, payload_size).map(|_| other()),
        45 => common::frame_packing_arrangement(r, true).map(|_| other()),
        // decoded_picture_hash (D.2.19), one hash per colour component.
        132 => {
            let hash_type = r.u(8, "hash_type")?;
            let components = match sps {
                Some(s) if s.chroma_format_idc == 0 => 1,
                _ => 3,
            };
            for _ in 0..components {
                match hash_type {
                    0 => {
                        r.bytes(16, "picture_md5")?;
                    }
                    1 => {
                        r.u(16, "picture_crc")?;
                    }
                    2 => {
                        r.u(32, "picture_checksum")?;
                    }
                    _ => break,
                }
            }
            Ok(other())
        }
        // time_code (D.2.27)
        136 => {
            let num_clock_ts = r.u(2, "num_clock_ts")?;
            for _ in 0..num_clock_ts {
                if r.flag("clock_timestamp_flag")? {
                    parse_time_code_timestamp(r)?;
                }
            }
            Ok(other())
        }
        147 => common::alternative_transfer_characteristics(r).map(|_| other()),
        // active_parameter_sets (D.2.21). The layer_sps_idx loop needs the
        // VPS layer count; it is empty for single-layer streams.
        129 => {
            r.u(4, "active_video_parameter_set_id")?;
            r.flag("self_contained_cvs_flag")?;
            r.flag("no_parameter_set_update_flag")?;
            let n = r.ue("num_sps_ids_minus1")?;
            for _ in 0..=n {
                r.ue("active_seq_parameter_set_id")?;
            }
            Ok(other())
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
