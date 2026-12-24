//! Sequence parameter set (7.3.2.2) including VUI and HRD parameters.

use crate::bitread::{BitReader, FieldSink};
use crate::h265::ptl::{parse_ptl, ProfileTierLevel};
use crate::Error;

/// HRD parameters (E.2.2).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HrdParams {
    pub nal_hrd_parameters_present: bool,
    pub vcl_hrd_parameters_present: bool,
    pub initial_cpb_removal_delay_length: u8,
    pub au_cpb_removal_delay_length: u8,
    pub dpb_output_delay_length: u8,
    pub sub_pic_hrd_params_present: bool,
    pub sub_pic_cpb_params_in_pic_timing_sei: bool,
    pub du_cpb_removal_delay_increment_length: u8,
    pub dpb_output_delay_du_length: u8,
    /// CpbCnt of the highest sub-layer (cpb_cnt_minus1 + 1).
    pub cpb_cnt: u32,
}

/// One decoded short-term reference picture set (resolved delta POCs from current).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShortTermRefPicSet {
    /// Negative delta POCs (past pictures). delta_poc_s0[0] is closest (e.g. -1).
    pub delta_poc_s0: Vec<i32>,
    pub used_by_curr_s0: Vec<bool>,
    /// Positive delta POCs (future pictures). delta_poc_s1[0] is closest (e.g. +1).
    pub delta_poc_s1: Vec<i32>,
    pub used_by_curr_s1: Vec<bool>,
}

impl ShortTermRefPicSet {
    pub fn num_negative(&self) -> usize {
        self.delta_poc_s0.len()
    }
    pub fn num_positive(&self) -> usize {
        self.delta_poc_s1.len()
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Vui {
    pub timing_info: Option<TimingInfo>,
    pub hrd: Option<HrdParams>,
    pub pic_struct_present_flag: bool,
    pub frame_field_info_present_flag: bool,
    pub video_full_range_flag: bool,
    pub colour_primaries: u8,
    pub transfer_characteristics: u8,
    /// `None` without a colour description.
    pub matrix_coefficients: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimingInfo {
    pub num_units_in_tick: u32,
    pub time_scale: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sps {
    pub sps_video_parameter_set_id: u8,
    pub max_sub_layers: u8,
    pub temporal_id_nesting_flag: bool,
    pub ptl: ProfileTierLevel,
    pub sps_seq_parameter_set_id: u32,
    pub chroma_format_idc: u32,
    pub separate_colour_plane_flag: bool,
    pub pic_width_in_luma_samples: u32,
    pub pic_height_in_luma_samples: u32,
    /// Conformance window offsets (left, right, top, bottom) in sub-sample units.
    pub conf_win: (u32, u32, u32, u32),
    pub bit_depth_luma: u8,
    pub bit_depth_chroma: u8,
    pub log2_max_pic_order_cnt_lsb: u8,
    /// max_dec_pic_buffering_minus1+1 per sub-layer.
    pub max_dec_pic_buffering: Vec<u32>,
    pub log2_min_luma_coding_block_size_minus3: u32,
    pub log2_diff_max_min_luma_coding_block_size: u32,
    pub log2_min_luma_transform_block_size_minus2: u32,
    pub log2_diff_max_min_luma_transform_block_size: u32,
    pub sample_adaptive_offset_enabled: bool,
    /// Decoded short-term RPS list.
    pub short_term_ref_pic_sets: Vec<ShortTermRefPicSet>,
    pub sps_temporal_mvp_enabled_flag: bool,
    pub long_term_ref_pics_present_flag: bool,
    pub num_long_term_ref_pics: u32,
    pub lt_ref_poc_lsb: Vec<u32>,
    pub lt_used_by_curr: Vec<bool>,
    pub vui: Option<Vui>,
}

impl Sps {
    pub fn coded_width(&self) -> u32 {
        self.pic_width_in_luma_samples
    }

    pub fn coded_height(&self) -> u32 {
        self.pic_height_in_luma_samples
    }

    /// Conformance-cropped display width in luma samples (7-19..7-22).
    pub fn display_width(&self) -> u32 {
        let sub_w = match self.chroma_format_idc {
            1 | 2 => 2u32,
            _ => 1,
        };
        self.coded_width() - (self.conf_win.0 + self.conf_win.1) * sub_w
    }

    /// Conformance-cropped display height in luma samples.
    pub fn display_height(&self) -> u32 {
        let sub_h = if self.chroma_format_idc == 1 { 2u32 } else { 1 };
        self.coded_height() - (self.conf_win.2 + self.conf_win.3) * sub_h
    }

    /// CTB (coding tree block) size in luma samples.
    pub fn ctb_size_y(&self) -> u32 {
        let log2_min = self.log2_min_luma_coding_block_size_minus3 + 3;
        1 << (log2_min + self.log2_diff_max_min_luma_coding_block_size)
    }

    /// Frame rate from VUI timing info (HEVC: time_scale / num_units_in_tick, no /2).
    pub fn frame_rate(&self) -> Option<(u32, u32)> {
        let t = self.vui.as_ref()?.timing_info?;
        if t.time_scale == 0 || t.num_units_in_tick == 0 {
            return None;
        }
        Some((t.time_scale, t.num_units_in_tick))
    }

    pub fn profile_name(&self) -> &'static str {
        self.ptl.profile_name()
    }

    /// Highest-layer max_dec_pic_buffering value.
    pub fn max_dec_pic_buffering_value(&self) -> u32 {
        self.max_dec_pic_buffering.last().copied().unwrap_or(1)
    }
}

pub fn parse_sps<S: FieldSink>(r: &mut BitReader<'_, S>) -> Result<Sps, Error> {
    r.group("seq_parameter_set_rbsp", |r| {
        let sps_video_parameter_set_id = r.u(4, "sps_video_parameter_set_id")? as u8;
        let max_sub_layers_minus1 = r.u(3, "sps_max_sub_layers_minus1")? as u8;
        let max_sub_layers = max_sub_layers_minus1 + 1;
        let temporal_id_nesting_flag = r.flag("sps_temporal_id_nesting_flag")?;

        let ptl = parse_ptl(r, true, max_sub_layers_minus1)?;

        let sps_seq_parameter_set_id = r.ue("sps_seq_parameter_set_id")?;
        let chroma_format_idc = r.ue("chroma_format_idc")?;
        let separate_colour_plane_flag = if chroma_format_idc == 3 {
            r.flag("separate_colour_plane_flag")?
        } else {
            false
        };

        let pic_width_in_luma_samples = r.ue("pic_width_in_luma_samples")?;
        let pic_height_in_luma_samples = r.ue("pic_height_in_luma_samples")?;

        let conf_win = if r.flag("conformance_window_flag")? {
            let l = r.ue("conf_win_left_offset")?;
            let ri = r.ue("conf_win_right_offset")?;
            let t = r.ue("conf_win_top_offset")?;
            let b = r.ue("conf_win_bottom_offset")?;
            (l, ri, t, b)
        } else {
            (0, 0, 0, 0)
        };

        let bit_depth_luma = r.ue("bit_depth_luma_minus8")? as u8 + 8;
        let bit_depth_chroma = r.ue("bit_depth_chroma_minus8")? as u8 + 8;
        let lsb_minus4 = r.ue("log2_max_pic_order_cnt_lsb_minus4")?;
        if lsb_minus4 > 12 {
            return Err(crate::Error::OutOfRange {
                field: "log2_max_pic_order_cnt_lsb_minus4",
                value: lsb_minus4 as i64,
                allowed: "0..=12",
            });
        }
        let log2_max_pic_order_cnt_lsb = lsb_minus4 as u8 + 4;

        let sub_layer_ordering_info_present_flag =
            r.flag("sps_sub_layer_ordering_info_present_flag")?;
        let start = if sub_layer_ordering_info_present_flag {
            0usize
        } else {
            max_sub_layers_minus1 as usize
        };
        let mut max_dec_pic_buffering = vec![0u32; max_sub_layers as usize];
        for entry in max_dec_pic_buffering
            .iter_mut()
            .take(max_sub_layers as usize)
            .skip(start)
        {
            *entry = r.ue("sps_max_dec_pic_buffering_minus1")? + 1;
            r.ue("sps_max_num_reorder_pics")?;
            r.ue("sps_max_latency_increase_plus1")?;
        }
        if !sub_layer_ordering_info_present_flag && max_sub_layers > 1 {
            let v = max_dec_pic_buffering[max_sub_layers_minus1 as usize];
            for entry in max_dec_pic_buffering
                .iter_mut()
                .take(max_sub_layers_minus1 as usize)
            {
                *entry = v;
            }
        }

        let log2_min_luma_coding_block_size_minus3 =
            r.ue("log2_min_luma_coding_block_size_minus3")?;
        let log2_diff_max_min_luma_coding_block_size =
            r.ue("log2_diff_max_min_luma_coding_block_size")?;
        // CtbLog2SizeY must land in 4..=6 (CTB 16..64); anything else makes
        // the shift in ctb_size_y() and every CTB-count derivation garbage.
        let ctb_log2 =
            log2_min_luma_coding_block_size_minus3 + 3 + log2_diff_max_min_luma_coding_block_size;
        if !(4..=6).contains(&ctb_log2) {
            return Err(crate::Error::OutOfRange {
                field: "CtbLog2SizeY",
                value: ctb_log2 as i64,
                allowed: "4..=6",
            });
        }
        let log2_min_luma_transform_block_size_minus2 =
            r.ue("log2_min_luma_transform_block_size_minus2")?;
        let log2_diff_max_min_luma_transform_block_size =
            r.ue("log2_diff_max_min_luma_transform_block_size")?;
        r.ue("max_transform_hierarchy_depth_inter")?;
        r.ue("max_transform_hierarchy_depth_intra")?;

        if r.flag("scaling_list_enabled_flag")? && r.flag("sps_scaling_list_data_present_flag")? {
            parse_scaling_list_data(r)?;
        }

        r.flag("amp_enabled_flag")?;
        let sample_adaptive_offset_enabled = r.flag("sample_adaptive_offset_enabled_flag")?;

        if r.flag("pcm_enabled_flag")? {
            r.u(4, "pcm_sample_bit_depth_luma_minus1")?;
            r.u(4, "pcm_sample_bit_depth_chroma_minus1")?;
            r.ue("log2_min_pcm_luma_coding_block_size_minus3")?;
            r.ue("log2_diff_max_min_pcm_luma_coding_block_size")?;
            r.flag("pcm_loop_filter_disabled_flag")?;
        }

        let num_short_term_ref_pic_sets = r.ue_max("num_short_term_ref_pic_sets", 64)?;
        let mut short_term_ref_pic_sets = Vec::with_capacity(num_short_term_ref_pic_sets as usize);
        for i in 0..num_short_term_ref_pic_sets {
            let rps =
                parse_st_ref_pic_set(r, i, num_short_term_ref_pic_sets, &short_term_ref_pic_sets)?;
            short_term_ref_pic_sets.push(rps);
        }

        let long_term_ref_pics_present_flag = r.flag("long_term_ref_pics_present_flag")?;
        let mut num_long_term_ref_pics = 0u32;
        let mut lt_ref_poc_lsb = Vec::new();
        let mut lt_used_by_curr = Vec::new();
        if long_term_ref_pics_present_flag {
            num_long_term_ref_pics = r.ue("num_long_term_ref_pics_sps")?;
            for _ in 0..num_long_term_ref_pics {
                let poc_lsb = r.u(log2_max_pic_order_cnt_lsb, "lt_ref_pic_poc_lsb_sps")? as u32;
                let used = r.flag("used_by_curr_pic_lt_sps_flag")?;
                lt_ref_poc_lsb.push(poc_lsb);
                lt_used_by_curr.push(used);
            }
        }

        let sps_temporal_mvp_enabled_flag = r.flag("sps_temporal_mvp_enabled_flag")?;
        r.flag("strong_intra_smoothing_enabled_flag")?;

        let vui = if r.flag("vui_parameters_present_flag")? {
            Some(parse_vui(r, max_sub_layers_minus1)?)
        } else {
            None
        };

        if r.flag("sps_extension_present_flag")? {
            let range = r.flag("sps_range_extension_flag")?;
            r.flag("sps_multilayer_extension_flag")?;
            r.flag("sps_3d_extension_flag")?;
            r.flag("sps_scc_extension_flag")?;
            r.u(4, "sps_extension_4bits")?;
            if range {
                r.group("sps_range_extension", |r| {
                    for f in [
                        "transform_skip_rotation_enabled_flag",
                        "transform_skip_context_enabled_flag",
                        "implicit_rdpcm_enabled_flag",
                        "explicit_rdpcm_enabled_flag",
                        "extended_precision_processing_flag",
                        "intra_smoothing_disabled_flag",
                        "high_precision_offsets_enabled_flag",
                        "persistent_rice_adaptation_enabled_flag",
                        "cabac_bypass_alignment_enabled_flag",
                    ] {
                        r.flag(f)?;
                    }
                    Ok(())
                })?;
            }
            // Multilayer, 3D and SCC extensions are not parsed.
            r.skip_rbsp_data();
        }

        Ok(Sps {
            sps_video_parameter_set_id,
            max_sub_layers,
            temporal_id_nesting_flag,
            ptl,
            sps_seq_parameter_set_id,
            chroma_format_idc,
            separate_colour_plane_flag,
            pic_width_in_luma_samples,
            pic_height_in_luma_samples,
            conf_win,
            bit_depth_luma,
            bit_depth_chroma,
            log2_max_pic_order_cnt_lsb,
            max_dec_pic_buffering,
            log2_min_luma_coding_block_size_minus3,
            log2_diff_max_min_luma_coding_block_size,
            log2_min_luma_transform_block_size_minus2,
            log2_diff_max_min_luma_transform_block_size,
            sample_adaptive_offset_enabled,
            short_term_ref_pic_sets,
            sps_temporal_mvp_enabled_flag,
            long_term_ref_pics_present_flag,
            num_long_term_ref_pics,
            lt_ref_poc_lsb,
            lt_used_by_curr,
            vui,
        })
    })
}

/// st_ref_pic_set(stRpsIdx) — 7.3.7 / 7.4.8. `num_sps_sets` is
/// num_short_term_ref_pic_sets; a slice header codes the set with that index.
pub(crate) fn parse_st_ref_pic_set<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    idx: u32,
    num_sps_sets: u32,
    prev_sets: &[ShortTermRefPicSet],
) -> Result<ShortTermRefPicSet, Error> {
    r.group("st_ref_pic_set", |r| {
        let inter = if idx > 0 {
            r.flag("inter_ref_pic_set_prediction_flag")?
        } else {
            false
        };

        if inter {
            // 7.4.8: inter_ref_pic_set_prediction path.
            let mut delta_idx = 1u32;
            if idx == num_sps_sets {
                delta_idx = r.ue("delta_idx_minus1")? + 1;
            }
            let ref_idx = (idx as i32 - delta_idx as i32) as usize;
            if ref_idx >= prev_sets.len() {
                return Err(Error::OutOfRange {
                    field: "delta_idx_minus1",
                    value: delta_idx as i64,
                    allowed: "1..=idx",
                });
            }
            let ref_set = &prev_sets[ref_idx];

            let delta_rps_sign = r.flag("delta_rps_sign")?;
            let abs_delta_rps = r.ue("abs_delta_rps_minus1")? as i32 + 1;
            let delta_rps = if delta_rps_sign {
                -abs_delta_rps
            } else {
                abs_delta_rps
            };

            // num entries in the ref_set = NumDeltaPocs[ref_idx]
            let num_ref = ref_set.num_negative() + ref_set.num_positive() + 1;
            let mut used_by_curr = vec![false; num_ref];
            let mut use_delta = vec![false; num_ref];
            for j in 0..num_ref {
                used_by_curr[j] = r.flag("used_by_curr_pic_flag")?;
                if !used_by_curr[j] {
                    use_delta[j] = r.flag("use_delta_flag")?;
                }
            }

            // (7-61), (7-62): flag j belongs to the negative entries first,
            // then the positive ones, then the reference picture itself.
            let num_pos = ref_set.num_positive();
            let num_neg = ref_set.num_negative();

            let mut new_s0: Vec<(i32, bool)> = Vec::new();
            let mut new_s1: Vec<(i32, bool)> = Vec::new();

            // S1 entries of ref_set → new delta = ref_s1[i] + delta_rps
            for (i, &d_ref) in ref_set.delta_poc_s1.iter().enumerate() {
                let d = d_ref + delta_rps;
                let j = num_neg + i;
                if used_by_curr[j] || use_delta[j] {
                    if d < 0 {
                        new_s0.push((d, used_by_curr[j]));
                    } else if d > 0 {
                        new_s1.push((d, used_by_curr[j]));
                    }
                    // d == 0: current pic, not included
                }
            }
            // S0 entries of ref_set → new delta = ref_s0[i] + delta_rps
            for (i, &d_ref) in ref_set.delta_poc_s0.iter().enumerate() {
                let d = d_ref + delta_rps;
                let j = i;
                if used_by_curr[j] || use_delta[j] {
                    if d < 0 {
                        new_s0.push((d, used_by_curr[j]));
                    } else if d > 0 {
                        new_s1.push((d, used_by_curr[j]));
                    }
                }
            }
            // The "current" ref_set picture at delta_rps
            {
                let j = num_neg + num_pos;
                if used_by_curr[j] || use_delta[j] {
                    if delta_rps < 0 {
                        new_s0.push((delta_rps, used_by_curr[j]));
                    } else if delta_rps > 0 {
                        new_s1.push((delta_rps, used_by_curr[j]));
                    }
                }
            }

            // Sort: s0 descending (closest-to-0 negative first: -1 before -2).
            new_s0.sort_by_key(|a| std::cmp::Reverse(a.0));
            // s1 ascending (closest positive first: +1 before +2).
            new_s1.sort_by_key(|a| a.0);

            Ok(ShortTermRefPicSet {
                delta_poc_s0: new_s0.iter().map(|&(d, _)| d).collect(),
                used_by_curr_s0: new_s0.iter().map(|&(_, u)| u).collect(),
                delta_poc_s1: new_s1.iter().map(|&(d, _)| d).collect(),
                used_by_curr_s1: new_s1.iter().map(|&(_, u)| u).collect(),
            })
        } else {
            // Direct coding path (7.4.8).
            let num_negative = r.ue_max("num_negative_pics", 16)? as usize;
            let num_positive = r.ue_max("num_positive_pics", 16)? as usize;

            let mut delta_poc_s0 = Vec::with_capacity(num_negative);
            let mut used_s0 = Vec::with_capacity(num_negative);
            let mut cum = 0i32;
            for _ in 0..num_negative {
                let delta = r.ue("delta_poc_s0_minus1")? as i32 + 1;
                cum -= delta;
                delta_poc_s0.push(cum);
                used_s0.push(r.flag("used_by_curr_pic_s0_flag")?);
            }

            let mut delta_poc_s1 = Vec::with_capacity(num_positive);
            let mut used_s1 = Vec::with_capacity(num_positive);
            cum = 0;
            for _ in 0..num_positive {
                let delta = r.ue("delta_poc_s1_minus1")? as i32 + 1;
                cum += delta;
                delta_poc_s1.push(cum);
                used_s1.push(r.flag("used_by_curr_pic_s1_flag")?);
            }

            Ok(ShortTermRefPicSet {
                delta_poc_s0,
                used_by_curr_s0: used_s0,
                delta_poc_s1,
                used_by_curr_s1: used_s1,
            })
        }
    })
}

/// scaling_list_data() — 7.3.4.
fn parse_scaling_list_data<S: FieldSink>(r: &mut BitReader<'_, S>) -> Result<(), Error> {
    r.group("scaling_list_data", |r| {
        for size_id in 0..4usize {
            let matrix_count = if size_id == 3 { 2 } else { 6 };
            for _ in 0..matrix_count {
                let pred_mode_flag = r.flag("scaling_list_pred_mode_flag")?;
                if !pred_mode_flag {
                    r.ue("scaling_list_pred_matrix_id_delta")?;
                } else {
                    // coeff count: sizeId==0 → 16, else 64; dc coeff at sizeId>1
                    let n_coeffs = if size_id == 0 { 16 } else { 64 };
                    if size_id > 1 {
                        r.se("scaling_list_dc_coef_minus8")?;
                    }
                    for _ in 0..n_coeffs {
                        r.se("scaling_list_delta_coef")?;
                    }
                }
            }
        }
        Ok(())
    })
}

/// VUI parameters (E.2.1).
fn parse_vui<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    max_sub_layers_minus1: u8,
) -> Result<Vui, Error> {
    r.group("vui_parameters", |r| {
        let mut vui = Vui::default();

        if r.flag("aspect_ratio_info_present_flag")? {
            let idc = r.u(8, "aspect_ratio_idc")?;
            if idc == 255 {
                r.u(16, "sar_width")?;
                r.u(16, "sar_height")?;
            }
        }
        if r.flag("overscan_info_present_flag")? {
            r.flag("overscan_appropriate_flag")?;
        }
        if r.flag("video_signal_type_present_flag")? {
            r.u(3, "video_format")?;
            vui.video_full_range_flag = r.flag("video_full_range_flag")?;
            if r.flag("colour_description_present_flag")? {
                vui.colour_primaries = r.u(8, "colour_primaries")? as u8;
                vui.transfer_characteristics = r.u(8, "transfer_characteristics")? as u8;
                vui.matrix_coefficients = Some(r.u(8, "matrix_coefficients")? as u8);
            }
        }
        if r.flag("chroma_loc_info_present_flag")? {
            r.ue("chroma_sample_loc_type_top_field")?;
            r.ue("chroma_sample_loc_type_bottom_field")?;
        }
        r.flag("neutral_chroma_indication_flag")?;
        r.flag("field_seq_flag")?;
        vui.frame_field_info_present_flag = r.flag("frame_field_info_present_flag")?;
        if r.flag("default_display_window_flag")? {
            r.ue("def_disp_win_left_offset")?;
            r.ue("def_disp_win_right_offset")?;
            r.ue("def_disp_win_top_offset")?;
            r.ue("def_disp_win_bottom_offset")?;
        }
        if r.flag("vui_timing_info_present_flag")? {
            let num_units_in_tick = r.u(32, "vui_num_units_in_tick")? as u32;
            let time_scale = r.u(32, "vui_time_scale")? as u32;
            vui.timing_info = Some(TimingInfo {
                num_units_in_tick,
                time_scale,
            });
            if r.flag("vui_poc_proportional_to_timing_flag")? {
                r.ue("vui_num_ticks_poc_diff_one_minus1")?;
            }
            if r.flag("vui_hrd_parameters_present_flag")? {
                vui.hrd = Some(parse_hrd(r, true, max_sub_layers_minus1)?);
            }
        }
        if r.flag("bitstream_restriction_flag")? {
            r.flag("tiles_fixed_structure_flag")?;
            r.flag("motion_vectors_over_pic_boundaries_flag")?;
            r.flag("restricted_ref_pic_lists_flag")?;
            r.ue("min_spatial_segmentation_idc")?;
            r.ue("max_bytes_per_pic_denom")?;
            r.ue("max_bits_per_min_cu_denom")?;
            r.ue("log2_max_mv_length_horizontal")?;
            r.ue("log2_max_mv_length_vertical")?;
        }

        Ok(vui)
    })
}

/// hrd_parameters(commonInfPresentFlag, maxNumSubLayersMinus1) — E.2.2.
/// We parse enough to extract the delay lengths; sub-layer CPB data is skipped.
pub(crate) fn parse_hrd<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    common_inf_present: bool,
    max_num_sub_layers_minus1: u8,
) -> Result<HrdParams, Error> {
    r.group("hrd_parameters", |r| {
        // Lengths inferred as 24 bits when absent (E.3.2).
        let mut hrd = HrdParams {
            nal_hrd_parameters_present: false,
            vcl_hrd_parameters_present: false,
            initial_cpb_removal_delay_length: 24,
            au_cpb_removal_delay_length: 24,
            dpb_output_delay_length: 24,
            sub_pic_hrd_params_present: false,
            sub_pic_cpb_params_in_pic_timing_sei: false,
            du_cpb_removal_delay_increment_length: 24,
            dpb_output_delay_du_length: 24,
            cpb_cnt: 1,
        };

        let mut nal_hrd_present = false;
        let mut vcl_hrd_present = false;

        if common_inf_present {
            nal_hrd_present = r.flag("nal_hrd_parameters_present_flag")?;
            vcl_hrd_present = r.flag("vcl_hrd_parameters_present_flag")?;
            hrd.nal_hrd_parameters_present = nal_hrd_present;
            hrd.vcl_hrd_parameters_present = vcl_hrd_present;
            if nal_hrd_present || vcl_hrd_present {
                hrd.sub_pic_hrd_params_present = r.flag("sub_pic_hrd_params_present_flag")?;
                if hrd.sub_pic_hrd_params_present {
                    r.u(8, "tick_divisor_minus2")?;
                    hrd.du_cpb_removal_delay_increment_length =
                        r.u(5, "du_cpb_removal_delay_increment_length_minus1")? as u8 + 1;
                    hrd.sub_pic_cpb_params_in_pic_timing_sei =
                        r.flag("sub_pic_cpb_params_in_pic_timing_sei_flag")?;
                    hrd.dpb_output_delay_du_length =
                        r.u(5, "dpb_output_delay_du_length_minus1")? as u8 + 1;
                }
                r.u(4, "bit_rate_scale")?;
                r.u(4, "cpb_size_scale")?;
                if hrd.sub_pic_hrd_params_present {
                    r.u(4, "cpb_size_du_scale")?;
                }
                hrd.initial_cpb_removal_delay_length =
                    r.u(5, "initial_cpb_removal_delay_length_minus1")? as u8 + 1;
                hrd.au_cpb_removal_delay_length =
                    r.u(5, "au_cpb_removal_delay_length_minus1")? as u8 + 1;
                hrd.dpb_output_delay_length = r.u(5, "dpb_output_delay_length_minus1")? as u8 + 1;
            }
        }

        // sub_layer HRD parameters loop — parse structure but discard CPB data.
        for _ in 0..=max_num_sub_layers_minus1 as usize {
            let fixed_general = r.flag("fixed_pic_rate_general_flag")?;
            let fixed_within_cvs = if !fixed_general {
                r.flag("fixed_pic_rate_within_cvs_flag")?
            } else {
                true
            };
            let low_delay = if fixed_within_cvs {
                r.ue("elemental_duration_in_tc_minus1")?;
                false
            } else {
                r.flag("low_delay_hrd_flag")?
            };
            let cpb_cnt = if !low_delay {
                r.ue_max("cpb_cnt_minus1", 31)? + 1
            } else {
                1u32
            };
            hrd.cpb_cnt = cpb_cnt;
            // sub_layer_hrd_parameters — skip CPB entries for nal/vcl if present.
            for _ in 0..if nal_hrd_present { 1 } else { 0 } + if vcl_hrd_present { 1 } else { 0 } {
                parse_sub_layer_hrd(r, cpb_cnt, hrd.sub_pic_hrd_params_present)?;
            }
        }

        Ok(hrd)
    })
}

/// sub_layer_hrd_parameters() — E.2.3 / E.3.3. Parses and discards CPB entries.
fn parse_sub_layer_hrd<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    cpb_cnt: u32,
    sub_pic_present: bool,
) -> Result<(), Error> {
    for _ in 0..cpb_cnt {
        r.ue("bit_rate_value_minus1")?;
        r.ue("cpb_size_value_minus1")?;
        if sub_pic_present {
            r.ue("cpb_size_du_value_minus1")?;
            r.ue("bit_rate_du_value_minus1")?;
        }
        r.flag("cbr_flag")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn u(&mut self, n: u32, v: u64) -> &mut Self {
            self.0.extend((0..n).rev().map(|i| v >> i & 1 == 1));
            self
        }

        fn ue(&mut self, v: u32) -> &mut Self {
            let len = (v + 1).ilog2();
            self.u(len, 0).u(len + 1, v as u64 + 1)
        }

        fn bytes(&self) -> Vec<u8> {
            let byte =
                |b: &[bool]| (0..8).fold(0, |v, i| v << 1 | *b.get(i).unwrap_or(&false) as u8);
            self.0.chunks(8).map(byte).collect()
        }
    }

    /// The first four sets of the HM random access configuration: each one
    /// after the first is predicted from the one before it.
    #[test]
    fn sps_with_predicted_ref_pic_sets() {
        let mut b = Bits::default();
        // One sub-layer; profile_tier_level() is 88 bits and the level.
        b.u(4, 0).u(3, 0).u(1, 1).u(44, 0).u(44, 0).u(8, 93);
        // sps id, 4:2:0, 416x240, no conformance window, 8 bits, POC lsb.
        b.ue(0).ue(1).ue(416).ue(240).u(1, 0).ue(0).ue(0).ue(4);
        // DPB sizes, block sizes, hierarchy depths.
        b.u(1, 1).ue(4).ue(2).ue(0);
        b.ue(0).ue(3).ue(0).ue(3).ue(0).ue(0);
        // Scaling lists, AMP, SAO and PCM off.
        b.u(4, 0);
        b.ue(4);
        // Set 0: -8, -10, -12, -16.
        b.ue(4).ue(0);
        for delta in [8, 2, 2, 4] {
            b.ue(delta - 1).u(1, 1);
        }
        // Sets 1 to 3: delta_rps, then used_by_curr_pic_flag (0 is followed
        // by use_delta_flag) per entry of the set before and the picture.
        for (delta_rps, used) in [
            (4, &[1, 1, 0, 0, 1][..]),
            (2, &[1, 1, 1, 1]),
            (1, &[1, 0, 1, 1, 1]),
        ] {
            b.u(1, 1).u(1, 0).ue(delta_rps - 1);
            for &u in used {
                b.u(1, u);
                if u == 0 {
                    b.u(1, 0);
                }
            }
        }
        // No long-term pictures, no VUI, no extension.
        b.u(5, 0);

        let sps = parse_sps(&mut BitReader::new(&b.bytes())).unwrap();
        let sets: Vec<_> = sps
            .short_term_ref_pic_sets
            .iter()
            .map(|s| (&s.delta_poc_s0[..], &s.delta_poc_s1[..]))
            .collect();
        assert_eq!(
            sets,
            [
                (&[-8, -10, -12, -16][..], &[][..]),
                (&[-4, -6], &[4]),
                (&[-2, -4], &[2, 6]),
                (&[-1], &[1, 3, 7]),
            ]
        );
    }
}
