//! H.265 analysis decoder: libde265 with the streamlens internals API
//! (CB/PB/TU grids, intra directions, per-CB QP, per-CTB bits, stage
//! planes).

use streamlens_types::analysis::{
    ArenaRange, BlockBits, Capture, CodingUnit, CoefficientPlane, FrameAnalysis, InterInfo,
    IntraInfo, LoopFilter, MotionVector, PlanarImage, PredMode, PredictionUnit, Rect, Sao,
    SignedImage, StagePlanes, Subsampling, SuperBlock, TransformUnit,
};
use streamlens_types::frame::Codec;

use crate::coefficients::compress;
use crate::crop::CropWindow;
use crate::decode::{Decoder, Picture};
use crate::ffi::de265::*;
use crate::Error;

pub(crate) struct H265Decoder {
    ctx: *mut de265_decoder_context,
    capture: Capture,
}

// The decoder context is owned exclusively by this value and libde265 is
// driven from one thread at a time.
unsafe impl Send for H265Decoder {}

impl H265Decoder {
    pub(crate) fn open(capture: Capture) -> Result<Self, Error> {
        // SAFETY: a fresh context; freed in Drop.
        let ctx = unsafe { de265_new_decoder() };
        if ctx.is_null() {
            return Err(Error::Decoder("de265_new_decoder returned null".into()));
        }
        enable_internals_params(ctx, capture);
        Ok(Self { ctx, capture })
    }

    /// Runs the decoder until it needs more input, collecting every picture
    /// it outputs. de265_decode advances roughly one NAL per call, and
    /// multi-slice AUs (plus AUD) deposit several NALs per AU, so it must
    /// run until it reports "waiting for input" (or `more == 0`).
    fn run(&mut self, out: &mut Vec<Picture>) -> Result<(), Error> {
        loop {
            let mut more = 0i32;
            // SAFETY: `ctx` is valid; a returned picture stays valid until
            // the next decode call, and is copied out before that.
            let (err, img) = unsafe {
                let err = de265_decode(self.ctx, &mut more);
                (err, de265_get_next_picture(self.ctx))
            };
            if !img.is_null() {
                // de265_get_next_picture already pops the picture; it must
                // not be released with de265_release_next_picture.
                out.push(unsafe { extract_picture(img, self.capture) }?);
                continue;
            }
            if err == de265_error_DE265_ERROR_WAITING_FOR_INPUT_DATA || more == 0 {
                return Ok(());
            }
            if err != de265_error_DE265_OK {
                log::warn!("de265_decode error: {err}");
            }
        }
    }
}

impl Drop for H265Decoder {
    fn drop(&mut self) {
        // SAFETY: `ctx` came from de265_new_decoder and is freed once.
        unsafe { de265_free_decoder(self.ctx) };
    }
}

impl Decoder for H265Decoder {
    fn decode(&mut self, au: &[u8], tag: u32, out: &mut Vec<Picture>) -> Result<(), Error> {
        // SAFETY: libde265 copies the pushed bytes. The tag rides on the
        // PTS, which libde265 attaches to the picture decoded from it.
        let err = unsafe {
            de265_push_data(
                self.ctx,
                au.as_ptr() as *const _,
                au.len() as i32,
                tag as i64,
                std::ptr::null_mut(),
            )
        };
        if err != de265_error_DE265_OK {
            return Err(Error::Decoder(format!("de265_push_data failed: {err}")));
        }
        self.run(out)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Error> {
        // SAFETY: `ctx` is valid.
        unsafe { de265_flush_data(self.ctx) };
        self.run(out)
    }
}

/// Copies pixels and builds the analysis of a decoded picture.
unsafe fn extract_picture(img: *const de265_image, capture: Capture) -> Result<Picture, Error> {
    let width = de265_get_image_width(img, 0) as u32;
    let height = de265_get_image_height(img, 0) as u32;
    let bit_depth = de265_get_bits_per_pixel(img, 0);
    let tag = de265_get_image_PTS(img) as u32;
    let chroma = de265_get_chroma_format(img);
    let (subsampling, channels) = if chroma == de265_chroma_de265_chroma_mono {
        (Subsampling::Cs400, 1)
    } else if chroma == de265_chroma_de265_chroma_420 {
        (Subsampling::Cs420, 3)
    } else if chroma == de265_chroma_de265_chroma_422 {
        (Subsampling::Cs422, 3)
    } else {
        (Subsampling::Cs444, 3)
    };

    let mut image = PlanarImage {
        width,
        height,
        bit_depth: bit_depth as u8,
        subsampling,
        planes: Vec::with_capacity(channels),
    };
    let bytes_per_sample = image.bytes_per_sample() as usize;
    for channel in 0..channels as i32 {
        let mut stride = 0i32;
        let src = de265_get_image_plane(img, channel, &mut stride);
        if src.is_null() {
            return Err(Error::Decoder(format!("libde265 plane {channel} missing")));
        }
        let row_bytes = de265_get_image_width(img, channel) as usize * bytes_per_sample;
        let rows = de265_get_image_height(img, channel) as usize;
        let mut plane = Vec::with_capacity(row_bytes * rows);
        for row in 0..rows {
            plane.extend_from_slice(std::slice::from_raw_parts(
                src.add(row * stride as usize),
                row_bytes,
            ));
        }
        image.planes.push(plane);
    }

    let poc = de265_internals_get_image_poc(img);
    let (mut x, mut y) = (0i32, 0i32);
    de265_internals_get_conformance_window_offset(img, &mut x, &mut y);
    let window = CropWindow {
        x: x as u32,
        y: y as u32,
        width,
        height,
    };
    let mut analysis = build_analysis(img, window, subsampling, poc);
    if capture.loop_filter {
        analysis.loop_filter = Some(read_loop_filter(img, window, analysis.superblock_size));
    }
    if capture.coefficients {
        analysis.coefficients = Some(read_coefficients(img, window, subsampling));
    }
    Ok(Picture {
        tag,
        image,
        analysis,
    })
}

fn enable_internals_params(ctx: *mut de265_decoder_context, capture: Capture) {
    for (param, on) in [
        (
            de265_internals_param_DE265_INTERNALS_DECODER_PARAM_SAVE_PREDICTION,
            capture.stages,
        ),
        (
            de265_internals_param_DE265_INTERNALS_DECODER_PARAM_SAVE_UNFILTERED,
            capture.stages,
        ),
        (
            de265_internals_param_DE265_INTERNALS_DECODER_PARAM_SAVE_TR_COEFF,
            capture.coefficients,
        ),
    ] {
        // SAFETY: `ctx` is valid and has not decoded anything yet.
        unsafe { de265_internals_set_parameter_bool(ctx, param, on as i32) };
    }
}

/// Copy an internals plane (prediction or unfiltered) into a `PlanarImage`.
/// Only 8-bit is supported; returns None if the plane pointer is null.
unsafe fn read_internals_plane_8bit(
    img: *const de265_image,
    signal: de265_internals_param,
    width: u32,
    height: u32,
    subsampling: Subsampling,
) -> Option<PlanarImage> {
    let mut stride0 = 0i32;
    let ptr0 = de265_internals_get_image_plane(img, signal, 0, &mut stride0);
    if ptr0.is_null() {
        return None;
    }

    let cw = de265_get_image_width(img, 1) as u32;
    let ch = de265_get_image_height(img, 1) as u32;
    let mut stride1 = 0i32;
    let mut stride2 = 0i32;
    let ptr1 = de265_internals_get_image_plane(img, signal, 1, &mut stride1);
    let ptr2 = de265_internals_get_image_plane(img, signal, 2, &mut stride2);

    let copy_plane = |p: *const u8, stride: i32, w: u32, h: u32| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h) as usize);
        for row in 0..h as usize {
            let row_ptr = p.add(row * stride as usize);
            out.extend_from_slice(std::slice::from_raw_parts(row_ptr, w as usize));
        }
        out
    };

    let luma = copy_plane(ptr0, stride0, width, height);
    let mut planes = vec![luma];
    if !ptr1.is_null() && !ptr2.is_null() {
        planes.push(copy_plane(ptr1, stride1, cw, ch));
        planes.push(copy_plane(ptr2, stride2, cw, ch));
    }

    Some(PlanarImage {
        width,
        height,
        bit_depth: 8,
        subsampling,
        planes,
    })
}

unsafe fn read_coefficients(
    img: *const de265_image,
    window: CropWindow,
    subsampling: Subsampling,
) -> Vec<CoefficientPlane> {
    let planes = if subsampling == Subsampling::Cs400 {
        1
    } else {
        3
    };
    let read = |p: usize| {
        let (mut stride, mut w, mut h) = (0i32, 0i32, 0i32);
        let data = de265_internals_get_coefficients(img, p as i32, &mut stride, &mut w, &mut h);
        let rows = (0..h as usize)
            .map(|y| std::slice::from_raw_parts(data.add(y * stride as usize), w as usize));
        compress(rows, window.plane_origin(subsampling, p))
    };
    (0..planes).map(read).collect()
}

unsafe fn read_loop_filter(
    img: *const de265_image,
    window: CropWindow,
    ctb_size: u32,
) -> LoopFilter {
    let (mut w, mut h) = (0i32, 0i32);
    de265_internals_get_edge_strength_layout(img, &mut w, &mut h);
    let mut units = vec![0u8; w as usize * h as usize];
    de265_internals_get_edge_strengths(img, units.as_mut_ptr());
    let (cols, rows) = window.grid(4);
    let edge_strengths = units
        .chunks_exact(w as usize)
        .take(rows.end as usize)
        .skip(rows.start as usize)
        .flat_map(|row| &row[cols.start as usize..cols.end as usize])
        .copied()
        .collect();

    let mut log2 = 0i32;
    de265_internals_get_CTB_Info_Layout(img, &mut w, &mut h, &mut log2);
    let mut ctbs = vec![de265_internals_sao::default(); w as usize * h as usize];
    de265_internals_get_CTB_sao(img, ctbs.as_mut_ptr());
    let (cols, rows) = window.grid(ctb_size);
    let sao = rows
        .flat_map(|row| cols.clone().map(move |col| (row * w as u32 + col) as usize))
        .map(|i| [0, 1, 2].map(|c| sao(&ctbs[i], c)))
        .collect();
    LoopFilter {
        edge_strengths,
        sao,
    }
}

fn sao(ctb: &de265_internals_sao, component: usize) -> Sao {
    let offsets = ctb.offsets[component];
    match ctb.type_[component] {
        1 => Sao::Band {
            position: ctb.band_position[component],
            offsets,
        },
        2 => Sao::Edge {
            class: ctb.eo_class[component],
            offsets,
        },
        _ => Sao::Off,
    }
}

/// Residual = unfiltered − predicted, per sample. libde265 can store the
/// residual itself, but only clamped to 8 bits.
fn residual(unfiltered: &PlanarImage, predicted: &PlanarImage) -> SignedImage {
    SignedImage {
        width: unfiltered.width,
        height: unfiltered.height,
        subsampling: unfiltered.subsampling,
        planes: unfiltered
            .planes
            .iter()
            .zip(&predicted.planes)
            .map(|(u, p)| {
                u.iter()
                    .zip(p)
                    .map(|(&u, &p)| u as i16 - p as i16)
                    .collect()
            })
            .collect(),
    }
}

/// Build a `FrameAnalysis` from the libde265 internals API for one picture.
fn build_analysis(
    img: *const de265_image,
    window: CropWindow,
    subsampling: Subsampling,
    poc: i32,
) -> FrameAnalysis {
    // --- CTB grid ---
    let (ctb_w, ctb_h, ctb_log2) = unsafe {
        let mut w = 0i32;
        let mut h = 0i32;
        let mut log2 = 0i32;
        de265_internals_get_CTB_Info_Layout(img, &mut w, &mut h, &mut log2);
        (w as usize, h as usize, log2 as u32)
    };
    let ctb_size = 1u32 << ctb_log2;

    let ctb_total = ctb_w * ctb_h;
    let mut ctb_slice: Vec<u16> = vec![0u16; ctb_total];
    unsafe {
        de265_internals_get_CTB_sliceIdx(img, ctb_slice.as_mut_ptr());
    }
    // The internals API reports the slice *segment address* (first CTB of
    // the slice), not an ordinal — renumber by first appearance in raster
    // order so "slice 1 of 2" doesn't show up as "slice 6400".
    {
        let mut ordinals: Vec<u16> = Vec::new();
        for s in ctb_slice.iter_mut() {
            let ord = match ordinals.iter().position(|&v| v == *s) {
                Some(i) => i as u16,
                None => {
                    ordinals.push(*s);
                    (ordinals.len() - 1) as u16
                }
            };
            *s = ord;
        }
    }

    // --- Per-CTB bit counts ---
    let mut ctb_bits_raw: Vec<u32> = vec![0u32; ctb_total];
    unsafe {
        de265_internals_get_CTB_bits(img, ctb_bits_raw.as_mut_ptr());
    }

    // --- CB grid ---
    let (cb_w, cb_h, cb_log2) = unsafe {
        let mut w = 0i32;
        let mut h = 0i32;
        let mut log2 = 0i32;
        de265_internals_get_CB_Info_Layout(img, &mut w, &mut h, &mut log2);
        (w as usize, h as usize, log2 as u32)
    };
    let cb_total = cb_w * cb_h;

    let mut cb_info: Vec<u16> = vec![0u16; cb_total];
    let mut cb_qp: Vec<i8> = vec![0i8; cb_total];
    unsafe {
        de265_internals_get_CB_info(img, cb_info.as_mut_ptr());
        de265_internals_get_CB_QP(img, cb_qp.as_mut_ptr());
    }

    // --- PB grid ---
    let (pb_w, pb_h, pb_log2) = unsafe {
        let mut w = 0i32;
        let mut h = 0i32;
        let mut log2 = 0i32;
        de265_internals_get_PB_Info_layout(img, &mut w, &mut h, &mut log2);
        (w as usize, h as usize, log2 as u32)
    };
    let pb_total = pb_w * pb_h;
    let pb_unit = 1u32 << pb_log2; // typically 4 pixels

    let mut ref_poc0: Vec<i16> = vec![0i16; pb_total];
    let mut ref_poc1: Vec<i16> = vec![0i16; pb_total];
    let mut mv_x0: Vec<i16> = vec![0i16; pb_total];
    let mut mv_y0: Vec<i16> = vec![0i16; pb_total];
    let mut mv_x1: Vec<i16> = vec![0i16; pb_total];
    let mut mv_y1: Vec<i16> = vec![0i16; pb_total];
    unsafe {
        de265_internals_get_PB_info(
            img,
            ref_poc0.as_mut_ptr(),
            ref_poc1.as_mut_ptr(),
            mv_x0.as_mut_ptr(),
            mv_y0.as_mut_ptr(),
            mv_x1.as_mut_ptr(),
            mv_y1.as_mut_ptr(),
        );
    }

    // --- IntraDir grid ---
    let (id_w, id_h, _id_log2) = unsafe {
        let mut w = 0i32;
        let mut h = 0i32;
        let mut log2 = 0i32;
        de265_internals_get_IntraDir_Info_layout(img, &mut w, &mut h, &mut log2);
        (w as usize, h as usize, log2 as u32)
    };
    let id_total = id_w * id_h;
    let mut intra_dir: Vec<u8> = vec![0u8; id_total];
    let mut intra_dir_chroma: Vec<u8> = vec![0u8; id_total];
    unsafe {
        de265_internals_get_intraDir_info(
            img,
            intra_dir.as_mut_ptr(),
            intra_dir_chroma.as_mut_ptr(),
        );
    }

    // --- TU grid ---
    let (tu_w, tu_h, tu_log2) = unsafe {
        let mut w = 0i32;
        let mut h = 0i32;
        let mut log2 = 0i32;
        de265_internals_get_TUInfo_Info_layout(img, &mut w, &mut h, &mut log2);
        (w as usize, h as usize, log2 as u32)
    };
    let tu_total = tu_w * tu_h;
    let mut tu_info: Vec<u8> = vec![0u8; tu_total];
    unsafe {
        de265_internals_get_TUInfo_info(img, tu_info.as_mut_ptr());
    }
    let min_tu_size = 1u32 << tu_log2;

    // --- Stage planes (prediction, unfiltered, residual; 8-bit only) ---
    let bit_depth = unsafe { de265_get_bits_per_pixel(img, 0) };
    let stages = if bit_depth <= 8 {
        let predicted = unsafe {
            read_internals_plane_8bit(
                img,
                de265_internals_param_DE265_INTERNALS_DECODER_PARAM_SAVE_PREDICTION,
                window.width,
                window.height,
                subsampling,
            )
        };
        let unfiltered = unsafe {
            read_internals_plane_8bit(
                img,
                de265_internals_param_DE265_INTERNALS_DECODER_PARAM_SAVE_UNFILTERED,
                window.width,
                window.height,
                subsampling,
            )
        };
        let residual = unfiltered
            .as_ref()
            .zip(predicted.as_ref())
            .map(|(u, p)| residual(u, p));
        StagePlanes {
            predicted,
            unfiltered,
            residual,
        }
    } else {
        // 10-bit: planes not filled (8-bit Main profile coverage only).
        StagePlanes::default()
    };

    // --- Build SuperBlocks from CTB grid ---
    let mut superblocks: Vec<SuperBlock> = Vec::with_capacity(ctb_total);
    // Arena storage: a handful of allocations per frame instead of per CU.
    let mut cus_arena: Vec<CodingUnit> = Vec::with_capacity(ctb_total * 4);
    let mut pus_arena: Vec<PredictionUnit> = Vec::with_capacity(ctb_total * 8);
    let mut tus_arena: Vec<TransformUnit> = Vec::with_capacity(ctb_total * 8);

    let (ctb_cols, ctb_rows) = window.grid(ctb_size);
    for ctb_row in ctb_rows {
        for ctb_col in ctb_cols.clone() {
            let ctb_idx = ctb_row as usize * ctb_w + ctb_col as usize;
            let slice_idx = ctb_slice[ctb_idx];
            let ctb_bits = ctb_bits_raw[ctb_idx];

            let ctb_x = ctb_col * ctb_size;
            let ctb_y = ctb_row * ctb_size;
            let Some(ctb_rect) = window.clip(Rect {
                x: ctb_x as u16,
                y: ctb_y as u16,
                w: ctb_size as u16,
                h: ctb_size as u16,
            }) else {
                continue;
            };

            // Collect CUs within this CTB from the CB grid.
            let cus = build_cus_for_ctb(
                &mut cus_arena,
                &mut pus_arena,
                &mut tus_arena,
                ctb_x as i32,
                ctb_y as i32,
                ctb_size,
                ctb_bits,
                &cb_info,
                &cb_qp,
                cb_w,
                cb_log2,
                pb_w,
                &ref_poc0,
                &ref_poc1,
                &mv_x0,
                &mv_y0,
                &mv_x1,
                &mv_y1,
                &intra_dir,
                &intra_dir_chroma,
                &tu_info,
                tu_w,
                min_tu_size,
                ctb_log2,
                pb_unit,
                window,
            );

            superblocks.push(SuperBlock {
                rect: ctb_rect,
                slice_index: slice_idx,
                tile_index: 0, // tile_index not exposed by internals API
                field: false,
                cus,
            });
        }
    }

    FrameAnalysis {
        codec: Codec::H265,
        width: window.width,
        height: window.height,
        crop_x: window.x,
        crop_y: window.y,
        superblock_size: ctb_size,
        cu_bits_estimated: true,
        poc,
        superblocks,
        cus: cus_arena,
        pus: pus_arena,
        tus: tus_arena,
        stages_supported: bit_depth <= 8,
        stages,
        loop_filter: None,
        coefficients: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cus_for_ctb(
    cus_arena: &mut Vec<CodingUnit>,
    pus_arena: &mut Vec<PredictionUnit>,
    tus_arena: &mut Vec<TransformUnit>,
    ctb_x: i32,
    ctb_y: i32,
    ctb_size: u32,
    ctb_bits: u32,
    cb_info: &[u16],
    cb_qp: &[i8],
    cb_w: usize,
    cb_log2: u32, // log2 of the min-CB unit size
    pb_w: usize,
    ref_poc0: &[i16],
    ref_poc1: &[i16],
    mv_x0: &[i16],
    mv_y0: &[i16],
    mv_x1: &[i16],
    mv_y1: &[i16],
    intra_dir: &[u8],
    intra_dir_chroma: &[u8],
    tu_info: &[u8],
    tu_w: usize,
    min_tu_size: u32,
    ctb_log2: u32,
    pb_unit: u32,
    window: CropWindow,
) -> ArenaRange {
    let cu_start = cus_arena.len() as u32;
    let min_cb_size = 1u32 << cb_log2;
    // Number of min-CB units that fit in one CTB dimension.
    let cbs_per_ctb_dim = (ctb_size / min_cb_size) as i32;

    // Iterate over every min-CB unit within this CTB.
    let ctb_cb_x = ctb_x / min_cb_size as i32;
    let ctb_cb_y = ctb_y / min_cb_size as i32;

    // First pass: collect (cu_area, cu_rect) for CUs in this CTB.
    // We need this to distribute ctb_bits proportionally to CU area.
    // (CABAC only gives byte-granularity per CTB, not per CU.)
    // (coded rect, visible rect, part_mode, pred, qp, depth)
    type CuParam = (Rect, Rect, u16, PredMode, i8, u8);
    let mut cu_areas: Vec<u32> = Vec::new();
    let mut cu_params: Vec<CuParam> = Vec::new();

    for local_row in 0..cbs_per_ctb_dim {
        for local_col in 0..cbs_per_ctb_dim {
            let cb_col = ctb_cb_x + local_col;
            let cb_row = ctb_cb_y + local_row;

            if cb_col < 0 || cb_row < 0 || cb_col >= cb_w as i32 {
                continue;
            }

            let cb_idx = cb_row as usize * cb_w + cb_col as usize;
            if cb_idx >= cb_info.len() {
                continue;
            }

            let v = cb_info[cb_idx];
            let log2_cb_size = v & 0x7;
            if log2_cb_size == 0 {
                continue;
            }

            let cb_size = 1u32 << log2_cb_size;
            let cu_rect = Rect {
                x: (cb_col as u32 * min_cb_size) as u16,
                y: (cb_row as u32 * min_cb_size) as u16,
                w: cb_size as u16,
                h: cb_size as u16,
            };
            let Some(visible) = window.clip(cu_rect) else {
                continue;
            };

            let part_mode = (v >> 3) & 0x7;
            let pred_mode_raw = (v >> 6) & 0x3;
            let qp = cb_qp[cb_idx];
            let depth = (ctb_log2 - log2_cb_size as u32) as u8;

            let pred = match pred_mode_raw {
                0 => PredMode::Intra,
                1 => PredMode::Inter,
                2 => PredMode::Skip,
                _ => PredMode::Inter,
            };

            let area = visible.w as u32 * visible.h as u32;
            cu_areas.push(area);
            cu_params.push((cu_rect, visible, part_mode, pred, qp, depth));
        }
    }

    // Total area of all CUs in this CTB (for proportional bit distribution).
    let total_area: u32 = cu_areas.iter().sum();

    for (i, params) in cu_params.iter().enumerate() {
        let (cu_rect, visible, part_mode, pred, qp, depth) = *params;

        // Distribute CTB bits proportionally to CU area (CABAC byte
        // granularity makes this approximate).
        let cu_bits = if total_area > 0 {
            Some(BlockBits {
                total: (ctb_bits as u64 * cu_areas[i] as u64 / total_area as u64) as u32,
            })
        } else {
            None
        };

        // --- Build PUs ---
        let pu_start = pus_arena.len() as u32;
        build_pus_into(
            pus_arena,
            cu_rect,
            window,
            part_mode,
            pred,
            pb_w,
            ref_poc0,
            ref_poc1,
            mv_x0,
            mv_y0,
            mv_x1,
            mv_y1,
            intra_dir,
            intra_dir_chroma,
            pb_unit,
        );

        // --- Build TUs ---
        let tu_start = tus_arena.len() as u32;
        collect_tus(
            cu_rect.x as u32,
            cu_rect.y as u32,
            cu_rect.w as u32,
            0,
            tu_info,
            tu_w,
            min_tu_size,
            window,
            tus_arena,
        );

        cus_arena.push(CodingUnit {
            rect: visible,
            depth,
            qp,
            pred,
            pus: ArenaRange {
                start: pu_start,
                len: pus_arena.len() as u32 - pu_start,
            },
            tus: ArenaRange {
                start: tu_start,
                len: tus_arena.len() as u32 - tu_start,
            },
            bits: cu_bits,
        });
    }

    ArenaRange {
        start: cu_start,
        len: cus_arena.len() as u32 - cu_start,
    }
}

/// Build PredictionUnits for a CU given its PartMode and pred type.
/// PartMode encoding from HEVC spec (Table 7-1):
///   0=2Nx2N, 1=2NxN, 2=Nx2N, 3=NxN, 4=2NxnU, 5=2NxnD, 6=nLx2N, 7=nRx2N
#[allow(clippy::too_many_arguments)]
fn build_pus_into(
    out: &mut Vec<PredictionUnit>,
    cu: Rect,
    window: CropWindow,
    part_mode: u16,
    pred: PredMode,
    pb_w: usize,
    ref_poc0: &[i16],
    ref_poc1: &[i16],
    mv_x0: &[i16],
    mv_y0: &[i16],
    mv_x1: &[i16],
    mv_y1: &[i16],
    intra_dir: &[u8],
    intra_dir_chroma: &[u8],
    pb_unit: u32,
) {
    // Partition rects within the CU (HEVC spec geometry, Table 7-1).
    // Fixed array: at most 4 partitions, and this runs per CU — no heap.
    let r = |x: u16, y: u16, w: u16, h: u16| Rect { x, y, w, h };
    let (h2, w2) = (cu.h / 2, cu.w / 2);
    let (h4, w4) = ((cu.h / 4).max(1), (cu.w / 4).max(1));
    let mut pu_rects = [cu; 4];
    let n_pus: usize = match part_mode {
        0 => 1, // 2Nx2N
        1 => {
            // 2NxN: two rows
            pu_rects[0] = r(cu.x, cu.y, cu.w, h2);
            pu_rects[1] = r(cu.x, cu.y + h2, cu.w, cu.h - h2);
            2
        }
        2 => {
            // Nx2N: two columns
            pu_rects[0] = r(cu.x, cu.y, w2, cu.h);
            pu_rects[1] = r(cu.x + w2, cu.y, cu.w - w2, cu.h);
            2
        }
        3 => {
            // NxN: four quadrants (only for min CB size, INTRA only)
            pu_rects[0] = r(cu.x, cu.y, w2, h2);
            pu_rects[1] = r(cu.x + w2, cu.y, cu.w - w2, h2);
            pu_rects[2] = r(cu.x, cu.y + h2, w2, cu.h - h2);
            pu_rects[3] = r(cu.x + w2, cu.y + h2, cu.w - w2, cu.h - h2);
            4
        }
        4 => {
            // 2NxnU: top quarter + bottom 3/4
            pu_rects[0] = r(cu.x, cu.y, cu.w, h4);
            pu_rects[1] = r(cu.x, cu.y + h4, cu.w, cu.h - h4);
            2
        }
        5 => {
            // 2NxnD: top 3/4 + bottom quarter
            pu_rects[0] = r(cu.x, cu.y, cu.w, cu.h - h4);
            pu_rects[1] = r(cu.x, cu.y + cu.h - h4, cu.w, h4);
            2
        }
        6 => {
            // nLx2N: left quarter + right 3/4
            pu_rects[0] = r(cu.x, cu.y, w4, cu.h);
            pu_rects[1] = r(cu.x + w4, cu.y, cu.w - w4, cu.h);
            2
        }
        7 => {
            // nRx2N: left 3/4 + right quarter
            pu_rects[0] = r(cu.x, cu.y, cu.w - w4, cu.h);
            pu_rects[1] = r(cu.x + cu.w - w4, cu.y, w4, cu.h);
            2
        }
        _ => 1,
    };

    for &pu_rect in &pu_rects[..n_pus] {
        let Some(rect) = window.clip(pu_rect) else {
            continue;
        };
        out.push({
            // Sample the PB grid at the PU's top-left unit.
            let pb_col = pu_rect.x as usize / pb_unit as usize;
            let pb_row = pu_rect.y as usize / pb_unit as usize;
            let pb_idx = pb_row * pb_w + pb_col;

            match pred {
                PredMode::Intra => {
                    let luma_mode = if pb_idx < intra_dir.len() {
                        intra_dir[pb_idx]
                    } else {
                        0
                    };
                    let chroma_raw = if pb_idx < intra_dir_chroma.len() {
                        intra_dir_chroma[pb_idx] & 0x3f // lower 6 bits
                    } else {
                        0
                    };
                    PredictionUnit {
                        rect,
                        intra: Some(IntraInfo {
                            luma_mode,
                            chroma_mode: chroma_raw,
                        }),
                        inter: None,
                    }
                }
                PredMode::Inter | PredMode::Skip => {
                    let (l0_poc, l1_poc) = if pb_idx < ref_poc0.len() {
                        (ref_poc0[pb_idx], ref_poc1[pb_idx])
                    } else {
                        (-1, -1)
                    };
                    let (x0, y0, x1, y1) = if pb_idx < mv_x0.len() {
                        (mv_x0[pb_idx], mv_y0[pb_idx], mv_x1[pb_idx], mv_y1[pb_idx])
                    } else {
                        (0, 0, 0, 0)
                    };

                    // ref_poc == -1 means that list is unused.
                    let mv0 = if l0_poc >= 0 {
                        Some(MotionVector { x: x0, y: y0 })
                    } else {
                        None
                    };
                    let mv1 = if l1_poc >= 0 {
                        Some(MotionVector { x: x1, y: y1 })
                    } else {
                        None
                    };

                    PredictionUnit {
                        rect,
                        inter: Some(InterInfo {
                            mv: [mv0, mv1],
                            mvd: [None, None],
                            ref_idx: [None, None],
                            ref_poc: [
                                if l0_poc >= 0 {
                                    Some(l0_poc as i32)
                                } else {
                                    None
                                },
                                if l1_poc >= 0 {
                                    Some(l1_poc as i32)
                                } else {
                                    None
                                },
                            ],
                            merge: None,
                        }),
                        intra: None,
                    }
                }
                PredMode::Direct | PredMode::Pcm => PredictionUnit {
                    rect,
                    inter: None,
                    intra: None,
                },
            }
        });
    }
}

/// Build TransformUnits for a CU.
///
/// TU grid stores per min-TU a byte:
///   bits 0:4 = split_transform_flag depth mask (bit k = split at depth k)
///   bit 7    = TU_FLAG_NONZERO_COEFF
///
/// We walk the implied quadtree within the CU.  A TU at depth `d` is split
/// if bit `d` of its top-left min-TU entry is set; leaf TUs are emitted.
#[allow(clippy::too_many_arguments)]
fn collect_tus(
    x: u32,
    y: u32,
    size: u32,
    depth: u8,
    tu_info: &[u8],
    tu_w: usize,
    min_tu_size: u32,
    window: CropWindow,
    out: &mut Vec<TransformUnit>,
) {
    // Look up the top-left min-TU of this block.
    let col = (x / min_tu_size) as usize;
    let row = (y / min_tu_size) as usize;
    let idx = row * tu_w + col;

    let info_byte = if idx < tu_info.len() { tu_info[idx] } else { 0 };
    // bit `depth` in bits 0:4 = split at this depth.
    let split = (info_byte >> depth) & 1 != 0;
    let nonzero = (info_byte >> 7) & 1 != 0;

    if split && size > min_tu_size {
        let half = size / 2;
        for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
            collect_tus(
                x + dx,
                y + dy,
                half,
                depth + 1,
                tu_info,
                tu_w,
                min_tu_size,
                window,
                out,
            );
        }
    } else {
        let visible = window.clip(Rect {
            x: x as u16,
            y: y as u16,
            w: size as u16,
            h: size as u16,
        });
        out.extend(visible.map(|rect| TransformUnit {
            rect,
            size: size as u8,
            depth,
            cbf_luma: nonzero,
            // libde265 internals don't expose chroma coded-block flags.
            cbf_cb: None,
            cbf_cr: None,
        }));
    }
}
