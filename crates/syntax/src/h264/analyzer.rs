//! Stateful H.264 access-unit analyzer.

use std::collections::HashMap;

use streamlens_types::FrameType;

use crate::analyzer::{
    AuAnalyzer, AuSummary, Insertion, NalSummary, ParameterSetStore, RecordedNal, StreamProps,
    Versions,
};
use crate::bitread::{BitReader, Recorder};
use crate::diag::{Diagnostics, Severity};
use crate::h264::sei::SeiPayload;
use crate::h264::slice::SliceType;
use crate::h264::{self, dpb::Dpb, poc::PocState, NalType, Pps, Sps};
use crate::nal::{iter_nals, unescape_rbsp};

#[derive(Default)]
pub struct H264Analyzer {
    sps: HashMap<u32, Versions<Sps>>,
    pps: HashMap<u32, Versions<Pps>>,
    /// SPS referenced by the last activated PPS (SEI parsing context).
    active_sps: Versions<u32>,
    poc_state: PocState,
    dpb: Dpb,
    /// POC from which on pictures are correct when decoding starts at the
    /// last keyframe, if that is a recovery point (not an IDR).
    recovery_poc: Option<i32>,
    /// Intra refresh: frame_num at which `recovery_poc` becomes known
    /// (recovery_frame_cnt after the recovery point, D.2.8).
    recovery_frame_num: Option<u32>,
    /// The last access unit, if it was a field that waits for its pair.
    first_field: Option<FirstField>,
    param_sets: ParameterSetStore,
}

struct FirstField {
    decode_index: u32,
    frame_num: u32,
    bottom: bool,
    is_ref: bool,
}

impl FirstField {
    /// Whether the field `sh` completes the frame (3.30, 3.31). The decoder
    /// pairs fields with the same rule.
    fn pairs_with(&self, sh: &h264::SliceHeader, is_ref: bool) -> bool {
        sh.field_pic_flag
            && sh.bottom_field_flag != self.bottom
            && sh.frame_num == self.frame_num
            && is_ref == self.is_ref
    }
}

impl H264Analyzer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sps(&self, id: u32) -> Option<&Sps> {
        self.sps.get(&id)?.latest()
    }

    pub fn pps(&self, id: u32) -> Option<&Pps> {
        self.pps.get(&id)?.latest()
    }
}

impl AuAnalyzer for H264Analyzer {
    fn analyze(
        &mut self,
        decode_index: u32,
        au: &[u8],
        diags: &mut Diagnostics,
    ) -> Option<AuSummary> {
        let mut nals = Vec::new();
        let mut first_slice: Option<(h264::NalHeader, h264::SliceHeader)> = None;
        // An access unit from a container can hold both fields of a frame.
        let mut other_field: Option<h264::SliceHeader> = None;
        let mut slice_count = 0u16;
        let mut recovery_frame_cnt = None;

        for nal in iter_nals(au) {
            if nal.bytes.is_empty() {
                continue;
            }
            let raw_type = nal.bytes[0] & 0x1F;
            let nal_type = NalType::from_raw(raw_type);
            nals.push(NalSummary {
                offset: nal.start_code_offset,
                size: nal.bytes.len() + (nal.payload_offset - nal.start_code_offset),
                raw_type,
                name: nal_type.name(),
                is_vcl: nal_type.is_vcl(),
                inserted: false,
            });

            let (rbsp, _) = unescape_rbsp(nal.bytes);
            let mut r = BitReader::new(&rbsp);
            let header = match h264::parse_nal_header(&mut r) {
                Ok(h) => h,
                Err(e) => {
                    let message = format!("{}: {e}", nal_type.name());
                    diags.push(decode_index, Severity::Error, message);
                    continue;
                }
            };

            let result: Result<(), crate::Error> = (|| {
                match header.nal_type {
                    NalType::Sps => {
                        let sps = h264::sps::parse_sps(&mut r)?;
                        if self.active_sps.latest().is_none() {
                            self.active_sps.set(decode_index, sps.seq_parameter_set_id);
                        }
                        self.param_sets
                            .insert(raw_type, sps.seq_parameter_set_id, nal.bytes);
                        let versions = self.sps.entry(sps.seq_parameter_set_id).or_default();
                        versions.set(decode_index, sps);
                    }
                    NalType::Pps => {
                        let pps = h264::pps::parse_pps(&mut r)?;
                        if !self.sps.contains_key(&pps.seq_parameter_set_id) {
                            return Err(crate::Error::MissingParameterSet {
                                what: "PPS",
                                referenced: "SPS",
                                id: pps.seq_parameter_set_id,
                            });
                        }
                        self.active_sps.set(decode_index, pps.seq_parameter_set_id);
                        self.param_sets
                            .insert(raw_type, pps.pic_parameter_set_id, nal.bytes);
                        let versions = self.pps.entry(pps.pic_parameter_set_id).or_default();
                        versions.set(decode_index, pps);
                    }
                    NalType::Sei => {
                        let sps = self.active_sps.latest().and_then(|id| self.sps(*id));
                        for msg in h264::sei::parse_sei(&mut r, sps)? {
                            if let SeiPayload::RecoveryPoint {
                                recovery_frame_cnt: cnt,
                                ..
                            } = msg.payload
                            {
                                recovery_frame_cnt = Some(cnt);
                            }
                        }
                    }
                    NalType::SliceIdr | NalType::SliceNonIdr => {
                        slice_count += 1;
                        if first_slice.is_none() {
                            let sh = self.parse_first_slice(&mut r, header)?;
                            first_slice = Some((header, sh));
                        } else if let (Some((_, first)), None) = (&first_slice, &other_field) {
                            if first.field_pic_flag {
                                let bottom = first.bottom_field_flag;
                                let sh = self.parse_first_slice(&mut r, header)?;
                                other_field = Some(sh).filter(|s| s.bottom_field_flag != bottom);
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            })();
            if let Err(e) = result {
                let message = format!("{}: {e}", nal_type.name());
                // A parameter set may come before the one it names; only a
                // picture needs both.
                let severity = match e {
                    crate::Error::MissingParameterSet { .. } if !nal_type.is_vcl() => {
                        Severity::Info
                    }
                    _ => Severity::Error,
                };
                diags.push(decode_index, severity, message);
            }
        }

        let (nal_header, sh) = first_slice?;
        let is_idr = nal_header.nal_type == NalType::SliceIdr;
        let is_ref = nal_header.nal_ref_idc != 0;
        let pps = self.pps(sh.pic_parameter_set_id)?.clone();
        let sps = self.sps(pps.seq_parameter_set_id)?.clone();
        self.active_sps.set(decode_index, pps.seq_parameter_set_id);

        let frame_type = match sh.slice_type {
            SliceType::I | SliceType::Si => FrameType::I,
            SliceType::P | SliceType::Sp => FrameType::P,
            SliceType::B => FrameType::B,
        };

        let first_field = self.first_field.take();
        if let Some(first) = first_field.filter(|f| f.pairs_with(&sh, is_ref)) {
            let poc = self.poc_state.compute(&sps, &sh, false, is_ref);
            if is_ref {
                self.dpb.mark_second_field(&sps, &sh, first.decode_index);
            }
            return Some(AuSummary {
                second_field: true,
                frame_type,
                is_idr: false,
                restarts_poc: false,
                is_keyframe: false,
                is_rasl: false,
                is_hidden: false,
                discards_prior: false,
                poc,
                temporal_id: 0,
                slice_qp: sh.slice_qp,
                slice_count,
                ref_frames: Default::default(),
                held: Default::default(),
                nals,
            });
        }

        let poc = self.poc_state.compute(&sps, &sh, is_idr, is_ref);
        let missing = match is_idr {
            true => 0,
            false => self.dpb.fill_gap(&sps, &sh),
        };
        if missing > 0 && !sps.gaps_in_frame_num_value_allowed_flag {
            let message = format!(
                "frame_num jumps to {}: {missing} reference pictures missing",
                sh.frame_num
            );
            diags.push(decode_index, Severity::Error, message);
        }
        let ref_frames = self.dpb.build_ref_lists(&sps, &sh, poc);
        let held = match is_idr {
            true => Default::default(),
            false => self.dpb.held(),
        };
        let mmco5 = self
            .dpb
            .mark_picture(&sps, &sh, decode_index, poc, is_ref, is_idr);
        if mmco5 {
            // TopFieldOrderCnt after the picture (8.2.1): its POC is 0 now.
            let top = sh.delta_pic_order_cnt_bottom.min(0).saturating_neg();
            self.poc_state.mmco5(top);
        }

        // A decode started at a recovery point cannot produce the pictures
        // before the recovery is complete (like H.265 RASL): the leading
        // pictures of an open GOP, and with intra refresh the recovery point
        // itself and the pictures up to recovery_frame_cnt later.
        let is_keyframe = is_idr || recovery_frame_cnt.is_some();
        if is_idr {
            self.recovery_poc = None;
            self.recovery_frame_num = None;
        } else if let Some(cnt) = recovery_frame_cnt {
            self.recovery_poc = Some(i32::MAX);
            self.recovery_frame_num =
                Some(sh.frame_num.wrapping_add(cnt) % (1 << sps.log2_max_frame_num));
        }
        if self.recovery_frame_num == Some(sh.frame_num)
            && (is_ref || recovery_frame_cnt == Some(0))
        {
            self.recovery_poc = Some(poc);
            self.recovery_frame_num = None;
        }
        let is_leading = self.recovery_poc.is_some_and(|k| poc < k);
        if mmco5 && !is_keyframe && self.recovery_frame_num.is_none() {
            self.recovery_poc = None;
        }

        if let Some(other) = other_field {
            self.poc_state.compute(&sps, &other, false, is_ref);
            if is_ref {
                self.dpb.mark_second_field(&sps, &other, decode_index);
            }
        } else if sh.field_pic_flag {
            self.first_field = Some(FirstField {
                decode_index,
                // MMCO 5 makes frame_num 0 too (7.4.3).
                frame_num: if mmco5 { 0 } else { sh.frame_num },
                bottom: sh.bottom_field_flag,
                is_ref,
            });
        }

        Some(AuSummary {
            second_field: false,
            frame_type,
            is_idr,
            restarts_poc: is_idr || mmco5,
            is_keyframe,
            is_rasl: is_leading,
            is_hidden: false,
            discards_prior: false,
            // MMCO 5 makes PicOrderCnt of its own picture 0 too (8.2.1).
            poc: if mmco5 { 0 } else { poc },
            temporal_id: 0,
            slice_qp: sh.slice_qp,
            slice_count,
            ref_frames,
            held,
            nals,
        })
    }

    fn parameter_sets_to_insert(&self, au: &[u8], summary: &mut AuSummary) -> Option<Insertion> {
        self.param_sets.splice(au, summary, &[7, 8], 9, |t| {
            let n = NalType::from_raw(t);
            (n.name(), n.is_vcl())
        })
    }

    fn stream_props(&self) -> Option<StreamProps> {
        let sps = self.active_sps.latest().and_then(|id| self.sps(*id))?;
        Some(StreamProps {
            profile: sps.profile_name().to_string(),
            level: format!("{}.{}", sps.level_idc / 10, sps.level_idc % 10),
            tier: None,
            width: sps.display_width(),
            height: sps.display_height(),
            bit_depth: sps.bit_depth_luma,
            chroma_format: match sps.chroma_format_idc {
                0 => "4:0:0",
                1 => "4:2:0",
                2 => "4:2:2",
                _ => "4:4:4",
            }
            .to_string(),
            frame_rate: sps.frame_rate(),
            full_range: sps.vui.as_ref().is_some_and(|v| v.video_full_range_flag),
            matrix_coefficients: sps.vui.as_ref().and_then(|v| v.matrix_coefficients),
        })
    }

    fn record_au(&self, decode_index: u32, au: &[u8]) -> Vec<RecordedNal> {
        let sps_at = |id| self.sps.get(&id)?.at(decode_index);
        let pps_at = |id| self.pps.get(&id)?.at(decode_index);
        let mut out = Vec::new();
        for nal in iter_nals(au) {
            if nal.bytes.is_empty() {
                continue;
            }
            let nal_type = NalType::from_raw(nal.bytes[0] & 0x1F);
            let (rbsp, emulation_prevention) = unescape_rbsp(nal.bytes);
            let mut r = BitReader::with_sink(&rbsp, Recorder::default());
            let result: Result<(), crate::Error> = (|| {
                let header = h264::parse_nal_header(&mut r)?;
                match header.nal_type {
                    NalType::AccessUnitDelimiter => {
                        r.u(3, "primary_pic_type")?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Sps => {
                        h264::sps::parse_sps(&mut r)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Pps => {
                        h264::pps::parse_pps(&mut r)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Sei => {
                        let sps = self.active_sps.at(decode_index).and_then(|id| sps_at(*id));
                        h264::sei::parse_sei(&mut r, sps)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::SliceIdr | NalType::SliceNonIdr => {
                        let mut peek = BitReader::new(r.remaining_data());
                        peek.ue("first_mb_in_slice")?;
                        peek.ue("slice_type")?;
                        let pps_id = peek.ue("pic_parameter_set_id")?;
                        let pps = pps_at(pps_id).ok_or(crate::Error::MissingParameterSet {
                            what: "slice",
                            referenced: "PPS",
                            id: pps_id,
                        })?;
                        let sps = sps_at(pps.seq_parameter_set_id).ok_or(
                            crate::Error::MissingParameterSet {
                                what: "PPS",
                                referenced: "SPS",
                                id: pps.seq_parameter_set_id,
                            },
                        )?;
                        h264::slice::parse_slice_header(&mut r, header, sps, pps)?;
                        // slice_data() starts byte-aligned under CABAC (7.3.4).
                        if pps.entropy_coding_mode_flag {
                            while !r.bit_pos().is_multiple_of(8) {
                                r.u(1, "cabac_alignment_one_bit")?;
                            }
                        }
                    }
                    _ => {}
                }
                Ok(())
            })();
            out.push(RecordedNal {
                name: nal_type.name(),
                offset: nal.start_code_offset,
                size: nal.bytes.len() + (nal.payload_offset - nal.start_code_offset),
                prefix: nal.payload_offset - nal.start_code_offset,
                header: 1,
                is_vcl: nal_type.is_vcl(),
                inserted: false,
                tree: r.sink.finish(),
                emulation_prevention,
                error: result.err().map(|e| e.to_string()),
            });
        }
        out
    }
}

impl H264Analyzer {
    fn parse_first_slice(
        &self,
        r: &mut BitReader<'_, crate::bitread::NoRecord>,
        header: h264::NalHeader,
    ) -> Result<h264::SliceHeader, crate::Error> {
        // Peek pic_parameter_set_id: first_mb ue, slice_type ue, pps_id ue.
        // Cheapest correct approach: parse a throwaway prefix on a clone.
        let mut peek = BitReader::new(r.remaining_data());
        peek.ue("first_mb_in_slice")?;
        peek.ue("slice_type")?;
        let pps_id = peek.ue("pic_parameter_set_id")?;

        let pps = self.pps(pps_id).ok_or(crate::Error::MissingParameterSet {
            what: "slice",
            referenced: "PPS",
            id: pps_id,
        })?;
        let sps = self
            .sps(pps.seq_parameter_set_id)
            .ok_or(crate::Error::MissingParameterSet {
                what: "PPS",
                referenced: "SPS",
                id: pps.seq_parameter_set_id,
            })?;
        h264::slice::parse_slice_header(r, header, sps, pps)
    }
}
