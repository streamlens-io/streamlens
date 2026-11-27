//! SEI message parsing (7.3.2.3, Annex D). Payloads the app consumes are
//! parsed structurally; the rest keep their type/size for the Stream Viewer.

use crate::bitread::{BitReader, FieldSink};
use crate::h264::Sps;
use crate::sei_common as common;
use crate::Error;

#[derive(Debug, Clone)]
pub enum SeiPayload {
    BufferingPeriod {
        seq_parameter_set_id: u32,
        /// (initial_cpb_removal_delay, initial_cpb_removal_delay_offset) per
        /// CPB of the NAL HRD, then the VCL HRD.
        nal_cpb: Vec<(u32, u32)>,
        vcl_cpb: Vec<(u32, u32)>,
    },
    PicTiming {
        cpb_removal_delay: u32,
        dpb_output_delay: u32,
        pic_struct: Option<u8>,
    },
    RecoveryPoint {
        recovery_frame_cnt: u32,
        exact_match_flag: bool,
    },
    /// Unparsed payload (type, size in bytes).
    Other { payload_type: u32, size: u32 },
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
            2 => "pan_scan_rect",
            3 => "filler_payload",
            4 => "user_data_registered_itu_t_t35",
            5 => "user_data_unregistered",
            6 => "recovery_point",
            45 => "frame_packing_arrangement",
            129 => "active_parameter_sets",
            137 => "mastering_display_colour_volume",
            144 => "content_light_level_info",
            147 => "alternative_transfer_characteristics",
            _ => "sei_payload",
        }
    }
}

/// Parses all SEI messages of a SEI NAL. `sps` is the currently-active (or
/// only) SPS; `pic_timing` cannot be decoded without its HRD lengths.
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
                "bit_equal_to_one",
                "bit_equal_to_zero",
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
        0 => {
            let seq_parameter_set_id = r.ue("seq_parameter_set_id")?;
            let mut nal_cpb = Vec::new();
            let mut vcl_cpb = Vec::new();
            if let Some(vui) = sps.and_then(|s| s.vui.as_ref()) {
                for (hrd, out) in [(&vui.nal_hrd, &mut nal_cpb), (&vui.vcl_hrd, &mut vcl_cpb)] {
                    if let Some(hrd) = hrd {
                        let len = hrd.initial_cpb_removal_delay_length;
                        for _ in 0..hrd.cpb_cnt {
                            let delay = r.u(len, "initial_cpb_removal_delay")? as u32;
                            let offset = r.u(len, "initial_cpb_removal_delay_offset")? as u32;
                            out.push((delay, offset));
                        }
                    }
                }
            }
            Ok(SeiPayload::BufferingPeriod {
                seq_parameter_set_id,
                nal_cpb,
                vcl_cpb,
            })
        }
        1 => {
            let vui = sps.and_then(|s| s.vui.as_ref());
            let hrd = vui.and_then(|v| v.nal_hrd.as_ref().or(v.vcl_hrd.as_ref()));
            let (mut cpb_removal_delay, mut dpb_output_delay) = (0, 0);
            if let Some(hrd) = hrd {
                cpb_removal_delay = r.u(hrd.cpb_removal_delay_length, "cpb_removal_delay")? as u32;
                dpb_output_delay = r.u(hrd.dpb_output_delay_length, "dpb_output_delay")? as u32;
            }
            let pic_struct = match vui {
                Some(v) if v.pic_struct_present_flag => Some(r.u(4, "pic_struct")? as u8),
                _ => None,
            };
            if let Some(ps) = pic_struct {
                // NumClockTS, Table D-1.
                let num_clock_ts = [1, 1, 1, 2, 2, 3, 3, 2, 3].get(ps as usize).copied();
                let time_offset_length = hrd.map_or(0, |h| h.time_offset_length);
                for _ in 0..num_clock_ts.unwrap_or(0) {
                    if r.flag("clock_timestamp_flag")? {
                        parse_clock_timestamp(r, time_offset_length)?;
                    }
                }
            }
            Ok(SeiPayload::PicTiming {
                cpb_removal_delay,
                dpb_output_delay,
                pic_struct,
            })
        }
        4 => common::user_data_registered_itu_t_t35(r, payload_size).map(|_| other()),
        5 => common::user_data_unregistered(r, payload_size).map(|_| other()),
        45 => common::frame_packing_arrangement(r, false).map(|_| other()),
        137 => common::mastering_display_colour_volume(r).map(|_| other()),
        144 => common::content_light_level_info(r).map(|_| other()),
        147 => common::alternative_transfer_characteristics(r).map(|_| other()),
        6 => {
            let recovery_frame_cnt = r.ue("recovery_frame_cnt")?;
            let exact_match_flag = r.flag("exact_match_flag")?;
            r.flag("broken_link_flag")?;
            r.u(2, "changing_slice_group_idc")?;
            Ok(SeiPayload::RecoveryPoint {
                recovery_frame_cnt,
                exact_match_flag,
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

/// One clock timestamp of `pic_timing` (D.1.3), with the derived
/// `hh:mm:ss:ff`.
fn parse_clock_timestamp<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    time_offset_length: u8,
) -> Result<(), Error> {
    r.group("clock_timestamp", |r| {
        r.u(2, "ct_type")?;
        r.flag("nuit_field_based_flag")?;
        r.u(5, "counting_type")?;
        let full = r.flag("full_timestamp_flag")?;
        r.flag("discontinuity_flag")?;
        r.flag("cnt_dropped_flag")?;
        let n_frames = r.u(8, "n_frames")?;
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
        if time_offset_length > 0 {
            r.i(time_offset_length, "time_offset")?;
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
