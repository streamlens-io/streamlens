//! Writes small H.264 streams with syntax that x264 cannot make: 32x32
//! pictures, all I_PCM macroblocks with one value per picture, or all skipped.

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    used: usize,
}

impl BitWriter {
    fn u(&mut self, bits: u32, value: u32) {
        for i in (0..bits).rev() {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> i & 1) as u8) << (7 - self.used % 8);
            self.used += 1;
        }
    }

    fn ue(&mut self, value: u32) {
        let len = (value + 1).ilog2();
        self.u(2 * len + 1, value + 1);
    }

    /// Adds the trailing bits and returns the Annex B NAL unit. These
    /// payloads need no emulation prevention.
    fn nal(mut self, header: u8) -> Vec<u8> {
        self.u(1, 1);
        [&[0, 0, 0, 1, header], self.bytes.as_slice()].concat()
    }
}

/// With `interlaced`, every picture has to be a field.
pub fn parameter_sets(interlaced: bool) -> Vec<u8> {
    let mut sps = BitWriter::default();
    sps.u(8, 77); // profile_idc: Main
    sps.u(8, 0); // constraint flags
    sps.u(8, 30); // level_idc
    sps.ue(0); // seq_parameter_set_id
    sps.ue(0); // log2_max_frame_num_minus4
    sps.ue(0); // pic_order_cnt_type
    sps.ue(1); // log2_max_pic_order_cnt_lsb_minus4
    sps.ue(2); // max_num_ref_frames
    sps.u(1, 0); // gaps_in_frame_num_value_allowed_flag
    sps.ue(1); // pic_width_in_mbs_minus1
    sps.ue(!interlaced as u32); // pic_height_in_map_units_minus1
    sps.u(1, !interlaced as u32); // frame_mbs_only_flag
    if interlaced {
        sps.u(1, 0); // mb_adaptive_frame_field_flag
    }
    sps.u(1, 1); // direct_8x8_inference_flag
    sps.u(1, 0); // frame_cropping_flag
    sps.u(1, 0); // vui_parameters_present_flag

    let mut pps = BitWriter::default();
    pps.ue(0); // pic_parameter_set_id
    pps.ue(0); // seq_parameter_set_id
    pps.u(1, 0); // entropy_coding_mode_flag
    pps.u(1, 0); // bottom_field_pic_order_in_frame_present_flag
    pps.ue(0); // num_slice_groups_minus1
    pps.ue(0); // num_ref_idx_l0_default_active_minus1
    pps.ue(0); // num_ref_idx_l1_default_active_minus1
    pps.u(1, 0); // weighted_pred_flag
    pps.u(2, 0); // weighted_bipred_idc
    pps.ue(0); // pic_init_qp_minus26
    pps.ue(0); // pic_init_qs_minus26
    pps.ue(0); // chroma_qp_index_offset
    pps.u(1, 0); // deblocking_filter_control_present_flag
    pps.u(1, 0); // constrained_intra_pred_flag
    pps.u(1, 0); // redundant_pic_cnt_present_flag

    [sps.nal(0x67), pps.nal(0x68)].concat()
}

#[derive(Clone, Copy, Default)]
pub struct Picture {
    pub idr: bool,
    pub reference: bool,
    pub frame_num: u32,
    pub poc_lsb: u32,
    /// The memory_management_control_operations with their arguments.
    pub mmcos: &'static [u32],
    /// The parity, for a field.
    pub bottom_field: Option<bool>,
    /// num_ref_idx_l0_active of a P picture that copies its first reference;
    /// 0 for an I picture.
    pub refs: u32,
    /// Sample value of an I picture, 16 or more.
    pub value: u8,
}

pub fn picture(p: Picture) -> Vec<u8> {
    let mut slice = BitWriter::default();
    slice.ue(0); // first_mb_in_slice
    slice.ue(if p.refs > 0 { 5 } else { 7 }); // slice_type: P or I
    slice.ue(0); // pic_parameter_set_id
    slice.u(4, p.frame_num);
    if let Some(bottom) = p.bottom_field {
        slice.u(1, 1); // field_pic_flag
        slice.u(1, bottom as u32); // bottom_field_flag
    }
    if p.idr {
        slice.ue(0); // idr_pic_id
    }
    slice.u(5, p.poc_lsb);
    if p.refs > 0 {
        slice.u(1, 1); // num_ref_idx_active_override_flag
        slice.ue(p.refs - 1); // num_ref_idx_l0_active_minus1
        slice.u(1, 0); // ref_pic_list_modification_flag_l0
    }
    if p.idr {
        slice.u(2, 0); // no_output_of_prior_pics_flag, long_term_reference_flag
    } else if p.reference {
        slice.u(1, !p.mmcos.is_empty() as u32); // adaptive_ref_pic_marking_mode_flag
        if !p.mmcos.is_empty() {
            p.mmcos.iter().for_each(|&v| slice.ue(v));
            slice.ue(0);
        }
    }
    slice.ue(0); // slice_qp_delta: se(0)
    let macroblocks = if p.bottom_field.is_some() { 2 } else { 4 };
    if p.refs > 0 {
        slice.ue(macroblocks); // mb_skip_run
    }
    for _ in 0..if p.refs > 0 { 0 } else { macroblocks } {
        slice.ue(25); // mb_type: I_PCM
        slice.used = slice.bytes.len() * 8;
        for _ in 0..384 {
            slice.u(8, p.value as u32);
        }
    }
    slice.nal(match (p.idr, p.reference) {
        (true, _) => 0x65,
        (_, true) => 0x61,
        (_, false) => 0x01,
    })
}
