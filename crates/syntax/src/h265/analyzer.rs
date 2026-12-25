//! Stateful H.265 access-unit analyzer.

use std::collections::HashMap;

use streamlens_types::FrameType;

use crate::analyzer::{
    AuAnalyzer, AuSummary, HeldPicture, Insertion, NalSummary, ParameterSetStore, RecordedNal,
    StreamProps, Versions,
};
use crate::bitread::{BitReader, Recorder};
use crate::diag::{Diagnostics, Severity};
use crate::h265::rps::{Dpb, References};
use crate::h265::sei::SeiPayload;
use crate::h265::slice::SliceType;
use crate::h265::{self, poc::PocState, NalType, Pps, Sps, Vps};
use crate::nal::{iter_nals, unescape_rbsp};

#[derive(Default)]
pub struct H265Analyzer {
    vps: HashMap<u8, Vps>,
    sps: HashMap<u32, Versions<Sps>>,
    pps: HashMap<u32, Versions<Pps>>,
    /// SPS id of the most recently activated parameter set (SEI parsing context).
    active_sps_id: Versions<u32>,
    poc_state: PocState,
    dpb: Dpb,
    /// A picture came after the start or the last end of sequence.
    in_sequence: bool,
    param_sets: ParameterSetStore,
}

impl H265Analyzer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sps(&self, id: u32) -> Option<&Sps> {
        self.sps.get(&id)?.latest()
    }

    pub fn pps(&self, id: u32) -> Option<&Pps> {
        self.pps.get(&id)?.latest()
    }

    pub fn vps(&self, id: u8) -> Option<&Vps> {
        self.vps.get(&id)
    }
}

impl AuAnalyzer for H265Analyzer {
    fn analyze(
        &mut self,
        decode_index: u32,
        au: &[u8],
        diags: &mut Diagnostics,
    ) -> Option<AuSummary> {
        let mut nals = Vec::new();
        let mut first_slice: Option<(h265::NalHeader, h265::SliceHeader)> = None;
        let mut slice_count = 0u16;
        let mut recovery_point = false;
        let mut sequence_ends = false;

        for nal in iter_nals(au) {
            if nal.bytes.len() < 2 {
                continue;
            }
            // HEVC NAL header is 2 bytes.
            let raw_type = (nal.bytes[0] >> 1) & 0x3F;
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
            let header = match h265::parse_nal_header(&mut r) {
                Ok(h) => h,
                Err(e) => {
                    let message = format!("{}: {e}", nal_type.name());
                    diags.push(decode_index, Severity::Error, message);
                    continue;
                }
            };

            // The base layer is the video; a second view or alpha layer has
            // parameter sets, slices and SEI of its own (F.8.1).
            if header.nuh_layer_id > 0 {
                continue;
            }

            let result: Result<(), crate::Error> = (|| {
                match header.nal_type {
                    NalType::Vps => {
                        let v = h265::vps::parse_vps(&mut r)?;
                        self.param_sets.insert(raw_type, v.vps_id as u32, nal.bytes);
                        self.vps.insert(v.vps_id, v);
                    }
                    NalType::Sps => {
                        let s = h265::sps::parse_sps(&mut r)?;
                        let id = s.sps_seq_parameter_set_id;
                        if self.active_sps_id.latest().is_none() {
                            self.active_sps_id.set(decode_index, id);
                        }
                        self.param_sets.insert(raw_type, id, nal.bytes);
                        self.sps.entry(id).or_default().set(decode_index, s);
                    }
                    NalType::Pps => {
                        let p = h265::pps::parse_pps(&mut r)?;
                        if !self.sps.contains_key(&p.pps_seq_parameter_set_id) {
                            return Err(crate::Error::MissingParameterSet {
                                what: "PPS",
                                referenced: "SPS",
                                id: p.pps_seq_parameter_set_id,
                            });
                        }
                        self.active_sps_id
                            .set(decode_index, p.pps_seq_parameter_set_id);
                        self.param_sets
                            .insert(raw_type, p.pps_pic_parameter_set_id, nal.bytes);
                        let versions = self.pps.entry(p.pps_pic_parameter_set_id).or_default();
                        versions.set(decode_index, p);
                    }
                    NalType::PrefixSei | NalType::SuffixSei => {
                        let sps = self.active_sps_id.latest().and_then(|id| self.sps(*id));
                        for msg in h265::sei::parse_sei(&mut r, sps)? {
                            if matches!(msg.payload, SeiPayload::RecoveryPoint { .. }) {
                                recovery_point = true;
                            }
                        }
                    }
                    // Some demuxers put it in front of the next picture.
                    NalType::Eos | NalType::Eob if first_slice.is_none() => {
                        self.in_sequence = false;
                    }
                    NalType::Eos | NalType::Eob => sequence_ends = true,
                    t if t.is_vcl() => {
                        // Count ALL VCL NALs as slice_count (independent or not).
                        slice_count += 1;
                        // Prefer the first independent segment: dependent
                        // segments only carry placeholder header fields.
                        if first_slice.as_ref().is_none_or(|(_, sh)| sh.dependent) {
                            let sh = self.parse_first_slice(&mut r, header)?;
                            if first_slice.is_none() || !sh.dependent {
                                first_slice = Some((header, sh));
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

        let pps = self.pps(sh.slice_pic_parameter_set_id)?.clone();
        let sps = self.sps(pps.pps_seq_parameter_set_id)?.clone();
        self.active_sps_id
            .set(decode_index, pps.pps_seq_parameter_set_id);

        let nal_type = nal_header.nal_type;
        let temporal_id = nal_header.temporal_id;
        let is_irap = nal_type.is_irap();
        let is_idr = nal_type.is_idr();
        if temporal_id >= sps.max_sub_layers {
            let message = format!(
                "TemporalId {temporal_id} is higher than sps_max_sub_layers_minus1 ({})",
                sps.max_sub_layers - 1
            );
            diags.push(decode_index, Severity::Warning, message);
        }

        // NoRaslOutputFlag (8.1.3): a new coded video sequence starts.
        let no_rasl_output = is_irap && (nal_type != NalType::Cra || !self.in_sequence);
        self.in_sequence = !sequence_ends;
        if no_rasl_output {
            self.dpb.clear();
        }

        // Compute POC (8.3.1).
        let poc = self.poc_state.compute(
            no_rasl_output,
            sh.pic_order_cnt_lsb,
            sps.log2_max_pic_order_cnt_lsb,
        );

        // Update prevTid0Pic state for qualifying pictures.
        if temporal_id == 0
            && !nal_type.is_rasl()
            && !nal_type.is_radl()
            && !nal_type.is_sub_layer_non_ref()
        {
            self.poc_state.update_prev_tid0(
                poc,
                sh.pic_order_cnt_lsb,
                sps.log2_max_pic_order_cnt_lsb,
            );
        }

        // Build ref lists and update DPB (8.3.2 / 8.3.4).
        let References { lists, held } = self.dpb.process(
            nal_type,
            poc,
            &sh.short_term_rps,
            &sh.lt_entries,
            sh.slice_type,
            &sh.num_ref_idx_active,
            &sh.ref_pic_list_mod,
            sps.max_dec_pic_buffering_value() + 1,
            sps.log2_max_pic_order_cnt_lsb,
        );

        for picture in held.iter().filter(|_| !nal_type.is_rasl()) {
            if let HeldPicture::Missing { name, value } = picture {
                let message = format!("the reference picture with {name} {value} is missing");
                diags.push(decode_index, Severity::Error, message);
            }
        }

        let frame_type = match sh.slice_type {
            SliceType::I => FrameType::I,
            SliceType::P => FrameType::P,
            SliceType::B => FrameType::B,
        };

        Some(AuSummary {
            second_field: false,
            frame_type,
            is_idr,
            restarts_poc: no_rasl_output,
            is_keyframe: is_irap || recovery_point,
            is_rasl: nal_type.is_rasl(),
            is_hidden: !sh.pic_output_flag,
            discards_prior: no_rasl_output
                && decode_index > 0
                && (nal_type == NalType::Cra || sh.no_output_of_prior_pics_flag),
            poc,
            temporal_id,
            slice_qp: sh.slice_qp,
            slice_count,
            ref_frames: lists,
            held,
            nals,
        })
    }

    fn parameter_sets_to_insert(&self, au: &[u8], summary: &mut AuSummary) -> Option<Insertion> {
        self.param_sets.splice(au, summary, &[32, 33, 34], 35, |t| {
            let n = NalType::from_raw(t);
            (n.name(), n.is_vcl())
        })
    }

    fn stream_props(&self) -> Option<StreamProps> {
        let sps = self.active_sps_id.latest().and_then(|id| self.sps(*id))?;
        Some(StreamProps {
            profile: sps.profile_name().to_string(),
            level: sps.ptl.level_name(),
            tier: Some(sps.ptl.tier_name().to_string()),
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
            if nal.bytes.len() < 2 {
                continue;
            }
            let nal_type = NalType::from_raw((nal.bytes[0] >> 1) & 0x3F);
            let (rbsp, emulation_prevention) = unescape_rbsp(nal.bytes);
            let mut r = BitReader::with_sink(&rbsp, Recorder::default());
            let result: Result<(), crate::Error> = (|| {
                let header = h265::parse_nal_header(&mut r)?;
                // The other layers have their own syntax (annex F).
                if header.nuh_layer_id > 0 {
                    return Ok(());
                }
                match header.nal_type {
                    NalType::Aud => {
                        r.u(3, "pic_type")?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Vps => {
                        h265::vps::parse_vps(&mut r)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Sps => {
                        h265::sps::parse_sps(&mut r)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::Pps => {
                        h265::pps::parse_pps(&mut r)?;
                        r.rbsp_trailing_bits()?;
                    }
                    NalType::PrefixSei | NalType::SuffixSei => {
                        let sps = self
                            .active_sps_id
                            .at(decode_index)
                            .and_then(|id| sps_at(*id));
                        h265::sei::parse_sei(&mut r, sps)?;
                        r.rbsp_trailing_bits()?;
                    }
                    t if t.is_vcl() => {
                        let mut peek = BitReader::new(r.remaining_data());
                        peek.flag("first_slice_segment_in_pic_flag")?;
                        if header.nal_type.is_irap() {
                            peek.flag("no_output_of_prior_pics_flag")?;
                        }
                        let pps_id = peek.ue("slice_pic_parameter_set_id")?;
                        let pps = pps_at(pps_id).ok_or(crate::Error::MissingParameterSet {
                            what: "slice",
                            referenced: "PPS",
                            id: pps_id,
                        })?;
                        let sps = sps_at(pps.pps_seq_parameter_set_id).ok_or(
                            crate::Error::MissingParameterSet {
                                what: "PPS",
                                referenced: "SPS",
                                id: pps.pps_seq_parameter_set_id,
                            },
                        )?;
                        h265::slice::parse_slice_header(&mut r, header, sps, pps)?;
                        // byte_alignment() ends slice_segment_header() (7.3.2.12).
                        r.u(1, "alignment_bit_equal_to_one")?;
                        while !r.bit_pos().is_multiple_of(8) {
                            r.u(1, "alignment_bit_equal_to_zero")?;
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
                header: 2,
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

impl H265Analyzer {
    fn parse_first_slice(
        &self,
        r: &mut BitReader<'_, crate::bitread::NoRecord>,
        header: h265::NalHeader,
    ) -> Result<h265::SliceHeader, crate::Error> {
        // We need PPS to finish parsing; peek it from the stream.
        // first_slice_segment_in_pic_flag u(1), then (if IRAP) no_output_of_prior_pics_flag u(1),
        // then slice_pic_parameter_set_id ue(v).
        let mut peek = BitReader::new(r.remaining_data());
        let first_flag = peek.flag("first_slice_segment_in_pic_flag")?;
        if header.nal_type.is_irap() {
            peek.flag("no_output_of_prior_pics_flag")?;
        }
        let pps_id = peek.ue("slice_pic_parameter_set_id")?;

        let pps = self.pps(pps_id).ok_or(crate::Error::MissingParameterSet {
            what: "slice",
            referenced: "PPS",
            id: pps_id,
        })?;
        let sps =
            self.sps(pps.pps_seq_parameter_set_id)
                .ok_or(crate::Error::MissingParameterSet {
                    what: "PPS",
                    referenced: "SPS",
                    id: pps.pps_seq_parameter_set_id,
                })?;
        let _ = first_flag;
        h265::slice::parse_slice_header(r, header, sps, pps)
    }
}
