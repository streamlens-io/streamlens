//! H.264 analysis decoder: libavcodec with the streamlens patches, which
//! export one `SLH264MBRecord` per macroblock (and optional stage planes) as
//! frame side data.

use std::sync::Arc;

use streamlens_types::analysis::{
    ArenaRange, BlockBits, Capture, CodingUnit, CoefficientPlane, FrameAnalysis, InterInfo,
    IntraInfo, LoopFilter, MotionVector, PlanarImage, PredMode, PredictionUnit, Rect, SignedImage,
    StagePlanes, Subsampling, SuperBlock, TransformUnit,
};
use streamlens_types::frame::Codec;

use crate::coefficients::compress;
use crate::crop::CropWindow;
use crate::decode::{Decoder, Picture};
use crate::ffi::ffmpeg::*;
use crate::ffi::{av_error_string, AVERROR_EAGAIN, AVERROR_EOF};
use crate::Error;

// MB_TYPE_* flags from libavcodec/mpegutils.h (verified against that header).
const MB_TYPE_INTRA4X4: u32 = 1 << 0;
const MB_TYPE_INTRA16X16: u32 = 1 << 1;
const MB_TYPE_INTRA_PCM: u32 = 1 << 2;
const MB_TYPE_16X16: u32 = 1 << 3;
const MB_TYPE_16X8: u32 = 1 << 4;
const MB_TYPE_8X16: u32 = 1 << 5;
const MB_TYPE_8X8: u32 = 1 << 6;
const MB_TYPE_INTERLACED: u32 = 1 << 7;
const MB_TYPE_DIRECT2: u32 = 1 << 8;
const MB_TYPE_SKIP: u32 = 1 << 17;

// FFmpeg intra4x4 mode codes that are internal DC fallbacks → map to standard DC (2).
const FFMPEG_LEFT_DC_PRED: i8 = 9;
const FFMPEG_TOP_DC_PRED: i8 = 10;
const FFMPEG_DC_128_PRED: i8 = 11;

struct AvState {
    codec_ctx: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
}

impl Drop for AvState {
    fn drop(&mut self) {
        unsafe {
            if !self.frame.is_null() {
                av_frame_free(&mut self.frame);
            }
            if !self.packet.is_null() {
                av_packet_free(&mut self.packet);
            }
            if !self.codec_ctx.is_null() {
                avcodec_free_context(&mut self.codec_ctx);
            }
        }
    }
}

// The codec context is owned exclusively by its decoder.
unsafe impl Send for AvState {}

pub(crate) struct H264Decoder {
    av: AvState,
    /// Previous frame's arena sizes (cus, pus, tus): pre-sizing avoids the
    /// realloc-copy chains that dominated I-frame analysis cost.
    arena_hint: (usize, usize, usize),
}

impl H264Decoder {
    pub(crate) fn open(capture: Capture) -> Result<Self, Error> {
        let av = open_h264_decoder(capture).map_err(|msg| Error::Ffmpeg {
            call: "open H.264 decoder",
            msg,
        })?;
        Ok(Self {
            av,
            arena_hint: (0, 0, 0),
        })
    }

    /// Collects every picture libavcodec has ready.
    fn receive(&mut self, out: &mut Vec<Picture>) -> Result<(), Error> {
        loop {
            // SAFETY: the context and frame are valid for the decoder's
            // lifetime; the frame is unreferenced after its data was copied.
            unsafe {
                match avcodec_receive_frame(self.av.codec_ctx, self.av.frame) {
                    AVERROR_EAGAIN | AVERROR_EOF => return Ok(()),
                    // A picture that failed to decode is skipped; the
                    // caller sees its tag missing.
                    e if e < 0 => {
                        log::warn!("avcodec_receive_frame: {}", av_error_string(e));
                        return Ok(());
                    }
                    _ => {}
                }
                let picture = extract_picture(self.av.frame, &mut self.arena_hint);
                av_frame_unref(self.av.frame);
                out.push(picture?);
            }
        }
    }
}

impl Decoder for H264Decoder {
    fn decode(&mut self, au: &[u8], tag: u32, out: &mut Vec<Picture>) -> Result<(), Error> {
        // SAFETY: the packet borrows `au` only for the send call;
        // libavcodec copies non-refcounted packet data.
        unsafe {
            let pkt = self.av.packet;
            av_packet_unref(pkt);
            (*pkt).data = au.as_ptr() as *mut u8;
            (*pkt).size = au.len() as i32;
            // The tag rides on pts, which libavcodec carries to the frame
            // decoded from this packet (also across frame threads).
            (*pkt).pts = tag as i64;
            loop {
                match avcodec_send_packet(self.av.codec_ctx, pkt) {
                    // Output must be drained before the packet is accepted.
                    AVERROR_EAGAIN => self.receive(out)?,
                    e if e < 0 => {
                        log::warn!("avcodec_send_packet: {}", av_error_string(e));
                        break;
                    }
                    _ => break,
                }
            }
            (*pkt).data = std::ptr::null_mut();
            (*pkt).size = 0;
        }
        self.receive(out)
    }

    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Error> {
        // SAFETY: a null packet enters draining mode.
        unsafe { avcodec_send_packet(self.av.codec_ctx, std::ptr::null()) };
        self.receive(out)
    }
}

/// Copies pixels and builds the analysis of a decoded AVFrame (call before
/// av_frame_unref).
unsafe fn extract_picture(
    avframe: *const AVFrame,
    arena_hint: &mut (usize, usize, usize),
) -> Result<Picture, Error> {
    let f = &*avframe;
    let (bit_depth, subsampling) = sample_format(f.format)?;
    let window = CropWindow {
        x: f.crop_left as u32,
        y: f.crop_top as u32,
        width: f.width as u32 - (f.crop_left + f.crop_right) as u32,
        height: f.height as u32 - (f.crop_top + f.crop_bottom) as u32,
    };
    let tag = (*avframe).pts as u32;

    let mut image = PlanarImage {
        width: window.width,
        height: window.height,
        bit_depth,
        subsampling,
        planes: Vec::with_capacity(3),
    };
    let sample = image.bytes_per_sample() as usize;
    for i in 0..3usize {
        let (pw, ph) = image.plane_dims(i);
        let row_bytes = pw as usize * sample;
        let stride = f.linesize[i] as usize;
        let (x, y) = window.plane_origin(subsampling, i);
        let src = f.data[i].add(y as usize * stride + x as usize * sample);
        let mut plane = Vec::with_capacity(row_bytes * ph as usize);
        for row in 0..ph as usize {
            plane.extend_from_slice(std::slice::from_raw_parts(src.add(row * stride), row_bytes));
        }
        image.planes.push(plane);
    }

    let analysis = build_analysis_from_avframe(
        avframe,
        window,
        (bit_depth, subsampling),
        tag as i32,
        arena_hint,
    );
    *arena_hint = (analysis.cus.len(), analysis.pus.len(), analysis.tus.len());
    Ok(Picture {
        tag,
        image,
        analysis,
    })
}

/// Bit depth and chroma format of a planar YUV (or GBR) pixel format.
fn sample_format(format: i32) -> Result<(u8, Subsampling), Error> {
    // SAFETY: returns null or a pointer to a static table entry.
    let desc = unsafe { av_pix_fmt_desc_get(format).as_ref() };
    desc.and_then(|d| {
        let subsampling = match (d.nb_components, d.log2_chroma_w, d.log2_chroma_h) {
            (3, 1, 1) => Subsampling::Cs420,
            (3, 1, 0) => Subsampling::Cs422,
            (3, 0, 0) => Subsampling::Cs444,
            _ => return None,
        };
        Some((d.comp[0].depth as u8, subsampling))
    })
    .ok_or_else(|| Error::UnsupportedFormat(format!("H.264 pixel format {format}")))
}

/// Open a libavcodec H.264 decoder context with the streamlens analysis export enabled.
fn open_h264_decoder(capture: Capture) -> Result<AvState, String> {
    unsafe {
        let codec = avcodec_find_decoder(AVCodecID_AV_CODEC_ID_H264);
        if codec.is_null() {
            return Err("avcodec_find_decoder(H264) returned null".into());
        }

        let mut ctx = avcodec_alloc_context3(codec);
        if ctx.is_null() {
            return Err("avcodec_alloc_context3 failed".into());
        }

        // Use FF_THREAD_FRAME for parallel frame decoding.
        // Analysis export is safe with frame threading after fixing sub_mb_type
        // and motion_val list-not-used slots to not capture stale pool data.
        (*ctx).thread_count = 0; // 0 = auto-detect
        (*ctx).thread_type = FF_THREAD_FRAME as i32;

        // We crop: FFmpeg clears the crop fields of the frame and rounds the
        // left edge down to its alignment.
        (*ctx).apply_cropping = 0;

        // Enable the streamlens per-MB analysis side data.
        let opt_name = c"export_sl_analysis";
        let ret = av_opt_set_int(
            ctx as *mut _,
            opt_name.as_ptr(),
            1,
            AV_OPT_SEARCH_CHILDREN as i32,
        );
        if ret < 0 {
            avcodec_free_context(&mut ctx);
            return Err(format!("av_opt_set_int export_sl_analysis failed: {}", ret));
        }

        // Pictures carry their tag, so the output order does not matter. In
        // output order the decoder guesses the reorder depth when the SPS
        // has none, and drops pictures until the guess is right.
        let ret = av_opt_set_int(
            ctx as *mut _,
            c"sl_decode_order".as_ptr(),
            1,
            AV_OPT_SEARCH_CHILDREN as i32,
        );
        if ret < 0 {
            avcodec_free_context(&mut ctx);
            return Err(format!("av_opt_set_int sl_decode_order failed: {}", ret));
        }

        // Stage-plane capture costs two frame copies per picture.
        for (option, on) in [
            (c"export_sl_stages", capture.stages),
            (c"export_sl_loop_filter", capture.loop_filter),
            (c"export_sl_coefficients", capture.coefficients),
        ] {
            let ret = av_opt_set_int(
                ctx as *mut _,
                option.as_ptr(),
                on as i64,
                AV_OPT_SEARCH_CHILDREN as i32,
            );
            if ret < 0 {
                avcodec_free_context(&mut ctx);
                return Err(format!("av_opt_set_int {option:?} failed: {ret}"));
            }
        }

        let ret = avcodec_open2(ctx, codec, std::ptr::null_mut());
        if ret < 0 {
            avcodec_free_context(&mut ctx);
            return Err(format!("avcodec_open2 failed: {}", ret));
        }

        let mut packet = av_packet_alloc();
        if packet.is_null() {
            avcodec_free_context(&mut ctx);
            return Err("av_packet_alloc failed".into());
        }

        let frame = av_frame_alloc();
        if frame.is_null() {
            av_packet_free(&mut packet);
            avcodec_free_context(&mut ctx);
            return Err("av_frame_alloc failed".into());
        }

        Ok(AvState {
            codec_ctx: ctx,
            packet,
            frame,
        })
    }
}

/// Build a `FrameAnalysis` from the AVFrame's AV_FRAME_DATA_SL_H264_ANALYSIS side data.
unsafe fn build_analysis_from_avframe(
    avframe: *const AVFrame,
    window: CropWindow,
    (bit_depth, subsampling): (u8, Subsampling),
    poc: i32,
    arena_hint: &(usize, usize, usize),
) -> FrameAnalysis {
    let (mb_cols, mb_rows) = window.grid(16);
    let mb_count = mb_cols.len() * mb_rows.len();

    let sd = av_frame_get_side_data(avframe, AVFrameSideDataType_AV_FRAME_DATA_SL_H264_ANALYSIS);

    let mut superblocks: Vec<SuperBlock> = Vec::with_capacity(mb_count);
    // Arena storage: one allocation per frame instead of per macroblock,
    // pre-sized from the previous frame (with headroom) so I-frames don't
    // pay for repeated realloc-copy growth.
    let mut cus: Vec<CodingUnit> = Vec::with_capacity(mb_count.max(arena_hint.0 * 11 / 10));
    let mut pus: Vec<PredictionUnit> =
        Vec::with_capacity((mb_count * 2).max(arena_hint.1 * 11 / 10));
    let mut tus: Vec<TransformUnit> =
        Vec::with_capacity((mb_count * 4).max(arena_hint.2 * 11 / 10));

    if !sd.is_null() {
        let blob = (*sd).data;
        let blob_size = (*sd).size;
        let hdr_size = std::mem::size_of::<SLH264AnalysisHeader>();

        if blob_size >= hdr_size {
            let hdr = &*(blob as *const SLH264AnalysisHeader);
            // Checked arithmetic: a corrupt header must not overflow the
            // size computation and defeat the bounds check below.
            let nb_mb = (hdr.mb_width as usize).saturating_mul(hdr.mb_height as usize);
            let required = nb_mb
                .saturating_mul(std::mem::size_of::<SLH264MBRecord>())
                .saturating_add(hdr_size);

            if blob_size >= required {
                let records =
                    std::slice::from_raw_parts(blob.add(hdr_size) as *const SLH264MBRecord, nb_mb);

                for mb_row in mb_rows.start..mb_rows.end.min(hdr.mb_height) {
                    for mb_col in mb_cols.start..mb_cols.end.min(hdr.mb_width) {
                        let rec = &records[(mb_row * hdr.mb_width + mb_col) as usize];
                        superblocks.extend(build_superblock(
                            rec,
                            mb_rect(mb_col, mb_row),
                            window,
                            (bit_depth, subsampling),
                            &mut cus,
                            &mut pus,
                            &mut tus,
                        ));
                    }
                }
            }
        }
    }

    // Fallback: emit empty superblocks if no side data.
    if superblocks.is_empty() {
        for mb_row in mb_rows {
            superblocks.extend(mb_cols.clone().filter_map(|mb_col| {
                Some(SuperBlock {
                    rect: window.clip(mb_rect(mb_col, mb_row))?,
                    slice_index: 0,
                    tile_index: 0,
                    field: false,
                    cus: ArenaRange::default(),
                    bits_outside_cus: 0,
                })
            }));
        }
    }

    let stages_supported = bit_depth == 8 && subsampling != Subsampling::Cs444;
    let stages = if stages_supported {
        parse_stages_from_avframe(avframe, window, subsampling)
    } else {
        StagePlanes::default()
    };

    FrameAnalysis {
        codec: Codec::H264,
        width: window.width,
        height: window.height,
        crop_x: window.x,
        crop_y: window.y,
        superblock_size: 16,
        poc,
        superblocks,
        cus,
        pus,
        tus,
        stages_supported,
        stages,
        loop_filter: read_loop_filter(avframe, window),
        coefficients: read_coefficients(avframe, window, subsampling),
    }
}

/// A macroblock in the coded picture.
fn mb_rect(col: u32, row: u32) -> Rect {
    Rect {
        x: (col * 16) as u16,
        y: (row * 16) as u16,
        w: 16,
        h: 16,
    }
}

/// Parse AV_FRAME_DATA_SL_H264_STAGES into a `StagePlanes`, computing
/// residual = unfiltered − predicted per sample as i16. The side data covers
/// whole macroblocks; the planes are cropped like the decoded picture so that
/// the two can be compared.
unsafe fn parse_stages_from_avframe(
    avframe: *const AVFrame,
    window: CropWindow,
    subsampling: Subsampling,
) -> StagePlanes {
    let sd = av_frame_get_side_data(avframe, AVFrameSideDataType_AV_FRAME_DATA_SL_H264_STAGES);
    if sd.is_null() {
        return StagePlanes::default();
    }

    let blob = (*sd).data;
    let blob_size = (*sd).size;
    let hdr_size = std::mem::size_of::<SLH264StagesHeader>();
    if blob_size < hdr_size {
        return StagePlanes::default();
    }

    let hdr = &*(blob as *const SLH264StagesHeader);
    let (w, h) = (window.width, window.height);
    if window.x + w > hdr.width || window.y + h > hdr.height {
        return StagePlanes::default();
    }

    // Validate that all planes fit within the blob.
    let luma_bytes = hdr.luma_stride as usize * hdr.height as usize;
    let chroma_bytes = hdr.chroma_stride as usize * hdr.chroma_height as usize;
    let required = hdr_size + 2 * (luma_bytes + 2 * chroma_bytes);
    if blob_size < required {
        return StagePlanes::default();
    }

    // Copies three planes, stripping strides to produce tightly-packed rows.
    let copy_image = |offsets: [u32; 3]| -> PlanarImage {
        let mut image = PlanarImage {
            width: w,
            height: h,
            bit_depth: 8,
            subsampling,
            planes: Vec::with_capacity(3),
        };
        for (i, offset) in offsets.into_iter().enumerate() {
            let stride = if i == 0 {
                hdr.luma_stride
            } else {
                hdr.chroma_stride
            } as usize;
            let (cols, rows) = image.plane_dims(i);
            let (cols, rows) = (cols as usize, rows as usize);
            let (x, y) = window.plane_origin(subsampling, i);
            let src = std::slice::from_raw_parts(
                blob.add(offset as usize + y as usize * stride + x as usize),
                stride * (rows - 1) + cols,
            );
            let mut plane = Vec::with_capacity(cols * rows);
            for r in 0..rows {
                plane.extend_from_slice(&src[r * stride..r * stride + cols]);
            }
            image.planes.push(plane);
        }
        image
    };
    let predicted = copy_image([hdr.off_pred_y, hdr.off_pred_cb, hdr.off_pred_cr]);
    let unfiltered = copy_image([hdr.off_unfilt_y, hdr.off_unfilt_cb, hdr.off_unfilt_cr]);

    // Residual = unfiltered − predicted, per sample, as i16.
    let residual = SignedImage {
        width: w,
        height: h,
        subsampling,
        planes: std::iter::zip(&unfiltered.planes, &predicted.planes)
            .map(|(u, p)| {
                std::iter::zip(u, p)
                    .map(|(&a, &b)| a as i16 - b as i16)
                    .collect()
            })
            .collect(),
    };

    StagePlanes {
        predicted: Some(Arc::new(predicted)),
        unfiltered: Some(Arc::new(unfiltered)),
        residual: Some(residual),
    }
}

/// `None` when the decoder does not capture the loop filter.
unsafe fn read_loop_filter(avframe: *const AVFrame, window: CropWindow) -> Option<LoopFilter> {
    let sd = av_frame_get_side_data(
        avframe,
        AVFrameSideDataType_AV_FRAME_DATA_SL_H264_LOOP_FILTER,
    )
    .as_ref()?;
    let hdr = &*(sd.data as *const SLH264AnalysisHeader);
    let mb_width = hdr.mb_width as usize;
    let blocks = std::slice::from_raw_parts(
        sd.data.add(std::mem::size_of::<SLH264AnalysisHeader>()),
        mb_width * hdr.mb_height as usize * SL_H264_EDGES_PER_MB as usize,
    );
    let (cols, rows) = window.grid(4);
    let edge_strengths = rows
        .flat_map(|row| cols.clone().map(move |col| (row as usize, col as usize)))
        .map(|(row, col)| {
            let mb = row / 4 * mb_width + col / 4;
            blocks[mb * SL_H264_EDGES_PER_MB as usize + row % 4 * 4 + col % 4]
        })
        .collect();
    Some(LoopFilter {
        edge_strengths,
        sao: Vec::new(),
    })
}

/// `None` when the decoder does not capture the coefficients.
unsafe fn read_coefficients(
    avframe: *const AVFrame,
    window: CropWindow,
    subsampling: Subsampling,
) -> Option<Vec<CoefficientPlane>> {
    let sd = av_frame_get_side_data(
        avframe,
        AVFrameSideDataType_AV_FRAME_DATA_SL_H264_COEFFICIENTS,
    )
    .as_ref()?;
    let hdr = *(sd.data as *const SLH264CoefficientsHeader);
    // libavcodec outputs grey chroma for monochrome streams.
    let planes = (0..3).filter(|&p| hdr.width[p] > 0).map(|p| {
        let crop = window.plane_origin(subsampling, p);
        let (width, len) = (
            hdr.width[p] as usize,
            (hdr.width[p] * hdr.height[p]) as usize,
        );
        let data = sd.data.add(hdr.offset[p] as usize);
        if hdr.bytes_per_coefficient == 2 {
            let plane = std::slice::from_raw_parts(data as *const i16, len);
            compress(plane.chunks_exact(width), crop)
        } else {
            let plane = std::slice::from_raw_parts(data as *const i32, len);
            compress(plane.chunks_exact(width), crop)
        }
    });
    Some(planes.collect())
}

/// `None` when the macroblock is outside the cropping window.
fn build_superblock(
    rec: &SLH264MBRecord,
    mb_rect: Rect,
    window: CropWindow,
    (bit_depth, subsampling): (u8, Subsampling),
    cus: &mut Vec<CodingUnit>,
    pus: &mut Vec<PredictionUnit>,
    tus: &mut Vec<TransformUnit>,
) -> Option<SuperBlock> {
    let rect = window.clip(mb_rect)?;
    let mbt = rec.mb_type;
    let slice_index = if rec.slice_id == 0xFFFF {
        0
    } else {
        rec.slice_id
    };
    let pred = mb_pred_mode(mbt);
    let pu_start = pus.len() as u32;
    push_mb_pus(rec, mb_rect, window, mbt, pred, pus);
    let tu_start = tus.len() as u32;
    let intra16x16 = rec.intra16x16_pred_mode != 0xFF;
    push_mb_tus(
        mb_rect,
        window,
        rec.transform_8x8 != 0,
        rec.cbp,
        subsampling != Subsampling::Cs444,
        intra16x16,
        tus,
    );

    let cu_start = cus.len() as u32;
    cus.push(CodingUnit {
        rect,
        depth: 0, // AVC macroblocks are always depth 0
        // libavcodec counts from 0 (QP'Y); QPY starts at -QpBdOffsetY (7.4.5).
        qp: rec.qp - 6 * (bit_depth as i8 - 8),
        pred,
        pus: ArenaRange {
            start: pu_start,
            len: pus.len() as u32 - pu_start,
        },
        tus: ArenaRange {
            start: tu_start,
            len: tus.len() as u32 - tu_start,
        },
        bits: Some(BlockBits { total: rec.bits }),
    });

    Some(SuperBlock {
        rect,
        slice_index,
        tile_index: 0,
        field: mbt & MB_TYPE_INTERLACED != 0,
        cus: ArenaRange {
            start: cu_start,
            len: 1,
        },
        bits_outside_cus: 0,
    })
}

fn mb_pred_mode(mbt: u32) -> PredMode {
    if mbt & MB_TYPE_INTRA_PCM != 0 {
        PredMode::Pcm
    } else if mbt & (MB_TYPE_INTRA4X4 | MB_TYPE_INTRA16X16) != 0 {
        PredMode::Intra
    } else if mbt & MB_TYPE_SKIP != 0 {
        PredMode::Skip
    } else if mbt & MB_TYPE_DIRECT2 != 0 {
        PredMode::Direct
    } else {
        PredMode::Inter
    }
}

fn push_mb_pus(
    rec: &SLH264MBRecord,
    mb_rect: Rect,
    window: CropWindow,
    mbt: u32,
    pred: PredMode,
    out: &mut Vec<PredictionUnit>,
) {
    match pred {
        PredMode::Intra | PredMode::Pcm => push_intra_pus(rec, mb_rect, window, mbt, out),
        // Skip and direct MBs carry their inferred partitions and vectors.
        PredMode::Inter | PredMode::Skip | PredMode::Direct => {
            push_inter_pus(rec, mb_rect, window, mbt, out)
        }
    }
}

fn push_intra_pus(
    rec: &SLH264MBRecord,
    mb_rect: Rect,
    window: CropWindow,
    mbt: u32,
    out: &mut Vec<PredictionUnit>,
) {
    if mbt & MB_TYPE_INTRA4X4 != 0 {
        // Intra_4x4 or, with the 8x8 transform, Intra_8x8. The modes are per
        // 4x4 block. Blocks fully outside the cropping window are dropped.
        let size = if rec.transform_8x8 != 0 { 8 } else { 4 };
        for y in (0..mb_rect.h).step_by(size as usize) {
            for x in (0..mb_rect.w).step_by(size as usize) {
                let Some(rect) = window.clip(Rect {
                    x: mb_rect.x + x,
                    y: mb_rect.y + y,
                    w: size,
                    h: size,
                }) else {
                    continue;
                };
                let raw_mode = rec.intra4x4_pred_modes[(y / 4 * 4 + x / 4) as usize];
                // Map FFmpeg internal DC variants to standard DC (mode 2).
                let luma_mode = if raw_mode == FFMPEG_LEFT_DC_PRED
                    || raw_mode == FFMPEG_TOP_DC_PRED
                    || raw_mode == FFMPEG_DC_128_PRED
                {
                    2u8
                } else if raw_mode >= 0 {
                    raw_mode as u8
                } else {
                    0u8
                };
                out.push(PredictionUnit {
                    rect,
                    intra: Some(IntraInfo {
                        luma_mode,
                        chroma_mode: map_chroma_mode(rec.chroma_pred_mode),
                    }),
                    inter: None,
                });
            }
        }
    } else if let Some(rect) = window.clip(mb_rect) {
        let (luma_mode, chroma_mode) = if mbt & MB_TYPE_INTRA16X16 != 0 {
            (
                rec.intra16x16_pred_mode,
                map_chroma_mode(rec.chroma_pred_mode),
            )
        } else {
            (0, 0) // PCM fallback.
        };
        out.push(PredictionUnit {
            rect,
            intra: Some(IntraInfo {
                luma_mode,
                chroma_mode,
            }),
            inter: None,
        });
    }
}

/// Map FFmpeg intra chroma mode codes; values ≥4 are internal DC variants → DC (0).
fn map_chroma_mode(raw: u8) -> u8 {
    if raw <= 3 {
        raw
    } else {
        0
    }
}

fn push_inter_pus(
    rec: &SLH264MBRecord,
    mb_rect: Rect,
    window: CropWindow,
    mbt: u32,
    out: &mut Vec<PredictionUnit>,
) {
    if mbt & MB_TYPE_16X16 != 0 {
        push_partitions(rec, mb_rect, window, (0, 0), 16, (16, 16), out);
    } else if mbt & MB_TYPE_16X8 != 0 {
        push_partitions(rec, mb_rect, window, (0, 0), 16, (16, 8), out);
    } else if mbt & MB_TYPE_8X16 != 0 {
        push_partitions(rec, mb_rect, window, (0, 0), 16, (8, 16), out);
    } else if mbt & MB_TYPE_8X8 != 0 {
        let sub_mb_type = rec.sub_mb_type; // packed field, copy out
        for (part, sub) in sub_mb_type.into_iter().enumerate() {
            let origin = (part as u16 % 2 * 8, part as u16 / 2 * 8);
            // FFmpeg reuses the MB flags for sub-macroblock types, one size
            // down: 16x16 means an unsplit 8x8 (IS_SUB_8X8 etc. in
            // libavcodec/h264dec.h).
            let size = if sub & MB_TYPE_16X8 != 0 {
                (8, 4)
            } else if sub & MB_TYPE_8X16 != 0 {
                (4, 8)
            } else if sub & MB_TYPE_8X8 != 0 {
                (4, 4)
            } else {
                (8, 8)
            };
            push_partitions(rec, mb_rect, window, origin, 8, size, out);
        }
    } else {
        push_partitions(rec, mb_rect, window, (0, 0), 16, (16, 16), out);
    }
}

/// Splits the `extent`-sized square at `origin` (relative to the MB) into
/// partitions. Partitions are clipped to the picture; those fully outside
/// the cropping window are dropped.
fn push_partitions(
    rec: &SLH264MBRecord,
    mb_rect: Rect,
    window: CropWindow,
    origin: (u16, u16),
    extent: u16,
    (w, h): (u16, u16),
    out: &mut Vec<PredictionUnit>,
) {
    for y in (origin.1..origin.1 + extent).step_by(h as usize) {
        for x in (origin.0..origin.0 + extent).step_by(w as usize) {
            let rect = window.clip(Rect {
                x: mb_rect.x + x,
                y: mb_rect.y + y,
                w,
                h,
            });
            out.extend(rect.map(|r| inter_pu(rec, r, (y / 4 * 4 + x / 4) as usize)));
        }
    }
}

/// Build one inter PredictionUnit from the partition's top-left 4x4 block
/// (raster index within the MB).
fn inter_pu(rec: &SLH264MBRecord, rect: Rect, blk4: usize) -> PredictionUnit {
    let blk8 = blk4 / 8 * 2 + blk4 % 4 / 2;
    // -1 = list not used by this 8x8.
    let ref_idx = [0, 1].map(|list| u8::try_from(rec.ref_idx[list][blk8]).ok());
    let mv = [0, 1].map(|list| {
        ref_idx[list].map(|_| MotionVector {
            x: rec.mv[list][blk4][0],
            y: rec.mv[list][blk4][1],
        })
    });
    PredictionUnit {
        rect,
        inter: Some(InterInfo {
            mv,
            mvd: [None, None],
            ref_idx,
            ref_poc: [None, None], // ref_poc not available from the analysis record.
            merge: None,
        }),
        intra: None,
    }
}

/// Emits the MB's transform grid with coded-ness from the CBP. MBs with no
/// coded residual at all (skip, uncoded inter) emit no TUs — except
/// intra16x16, whose luma DC block is always transmitted.
fn push_mb_tus(
    mb_rect: Rect,
    window: CropWindow,
    transform_8x8: bool,
    cbp: u8,
    has_chroma_cbp: bool,
    intra16x16: bool,
    out: &mut Vec<TransformUnit>,
) {
    let luma = cbp & 0xF;
    let chroma = (cbp >> 4) & 0x3;
    if luma == 0 && chroma == 0 && !intra16x16 {
        return;
    }
    // 8x8 DCT → four 8x8 TUs; otherwise sixteen 4x4 TUs.
    let (n, size, per_row) = if transform_8x8 {
        (4u16, 8, 2)
    } else {
        (16u16, 4, 4)
    };
    for i in 0..n {
        let col = i % per_row;
        let row = i / per_row;
        // CBP luma granularity is the 8x8 quadrant this TU falls in.
        let quad = (row * size / 8) * 2 + (col * size / 8);
        let Some(rect) = window.clip(Rect {
            x: mb_rect.x + col * size,
            y: mb_rect.y + row * size,
            w: size,
            h: size,
        }) else {
            continue;
        };
        out.push(TransformUnit {
            rect,
            size: size as u8,
            depth: 0,
            // Intra16x16 always codes the luma DC coefficient of every
            // 4x4 block; the CBP quadrant bits only cover AC.
            cbf_luma: luma & (1 << quad) != 0 || intra16x16,
            // Chroma CBP is per-MB (both components jointly); 4:4:4 video
            // has none, its chroma is coded like luma.
            cbf_cb: has_chroma_cbp.then_some(chroma > 0),
            cbf_cr: has_chroma_cbp.then_some(chroma > 0),
        });
    }
}
