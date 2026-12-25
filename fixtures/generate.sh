#!/usr/bin/env bash
# Generates the committed test fixtures. Requires ffmpeg with libx264/libx265.
set -euo pipefail
cd "$(dirname "$0")"

SRC="testsrc2=size=320x240:rate=25:duration=3"
FF="ffmpeg -hide_banner -loglevel error -y"

# H.264: B-frames, CABAC, multiple slices — progressive MP4
$FF -f lavfi -i "$SRC" -c:v libx264 -profile:v high -bf 2 -g 25 \
    -slices 2 -pix_fmt yuv420p h264_prog.mp4

# H.264 interlaced (tff), raw Annex B elementary stream
$FF -f lavfi -i "$SRC" -c:v libx264 -flags +ilme+ildct -x264-params "tff=1" \
    -pix_fmt yuv420p h264_interlaced.264

# H.264 with field and frame macroblocks (MBAFF) and some at QP 0, no
# deblocking: the unfiltered picture equals the decoded one
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx264 -crf 12 -bf 2 -flags +ilme+ildct \
    -x264-params "tff=1:no-deblock=1" -pix_fmt yuv420p h264_mbaff.264

# H.264 of a source with two fields per frame: field and frame macroblocks,
# with deblocking between them
$FF -f lavfi -i "testsrc2=size=320x240:rate=50,tinterlace=mode=interleave_top" \
    -frames:v 5 -c:v libx264 -bf 2 -flags +ilme+ildct -x264-params "tff=1" \
    -pix_fmt yuv420p h264_field_macroblocks.264

# H.264 with a cropped right and bottom edge; without deblocking the
# unfiltered picture equals the decoded one
$FF -f lavfi -i "testsrc2=size=318x238:rate=25" -frames:v 5 -c:v libx264 \
    -bf 2 -x264-params "no-deblock=1" -pix_fmt yuv420p h264_cropped.264

# H.264 4:2:2 (twice the chroma rows of 4:2:0), 4:4:4, and 10-bit 4:2:2 with
# a crop on all sides and one QP per picture
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx264 -pix_fmt yuv422p h264_422.264
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx264 -pix_fmt yuv444p h264_444.264
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx264 -pix_fmt yuv422p10le \
    -qp 36 -x264-params "aq-mode=0" \
    -bsf:v h264_metadata=crop_left=6:crop_right=10:crop_top=20:crop_bottom=4 \
    h264_422_10bit.264

# H.264 with lossless macroblocks, and 10-bit 4:4:4 without deblocking: the
# decoded samples next to a block are those that it is predicted from
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx264 -qp 0 -pix_fmt yuv420p \
    h264_lossless.264
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx264 -x264-params "no-deblock=1" \
    -pix_fmt yuv444p10le h264_444_10bit.264

# H.264 in MPEG-TS
$FF -f lavfi -i "$SRC" -c:v libx264 -profile:v main -bf 2 -g 25 \
    -pix_fmt yuv420p -f mpegts h264.ts

# H.264 open GOP in MPEG-TS: non-IDR keyframes (recovery point SEI) whose
# leading B-frames reference the previous GOP
$FF -f lavfi -i "$SRC" -c:v libx264 -profile:v high -bf 2 -g 25 \
    -x264-params "open-gop=1:keyint=25:min-keyint=25:scenecut=0" \
    -pix_fmt yuv420p -f mpegts h264_opengop.ts

# H.264 intra refresh: recovery points without an IDR or I-frame, from which
# decoding is correct only after recovery_frame_cnt frames
$FF -f lavfi -i "$SRC" -c:v libx264 -bf 2 -g 25 \
    -x264-params "intra-refresh=1" -pix_fmt yuv420p h264_intra_refresh.264

# H.264 raw elementary stream (Annex B)
$FF -f lavfi -i "$SRC" -c:v libx264 -profile:v high -bf 2 -g 25 \
    -slices 2 -pix_fmt yuv420p h264_prog.264

# The first pictures of h264_prog.264 with a crop on all sides, more than one
# macroblock at the top
$FF -i h264_prog.264 -frames:v 5 -c copy \
    -bsf:v h264_metadata=crop_left=6:crop_right=10:crop_top=20:crop_bottom=4 \
    h264_cropped_all_sides.264

# H.264 with all partition sizes, several references and a cropped bottom
# macroblock row; no weighted prediction, so the prediction can be rebuilt
# from the motion vectors alone
$FF -f lavfi -i "testsrc2=size=320x180:rate=25:duration=1" -c:v libx264 \
    -preset slower -bf 3 -x264-params "partitions=all:ref=4:weightp=0:weightb=0" \
    -pix_fmt yuv420p h264_partitions.mp4

# HEVC 8-bit MP4 (B-frames, SAO on)
$FF -f lavfi -i "$SRC" -c:v libx265 -x265-params "bframes=2:keyint=25:sao=1" \
    -pix_fmt yuv420p -tag:v hvc1 hevc_8bit.mp4

# HEVC 4:4:4 without in-loop filters: the unfiltered picture equals the
# decoded one
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx265 \
    -x265-params "bframes=2:no-deblock=1:sao=0" -pix_fmt yuv444p hevc_444.265

# The first pictures of hevc_8bit.265 with a crop on all sides, more than one
# CTU at the top
$FF -i hevc_8bit.265 -frames:v 5 -c copy \
    -bsf:v hevc_metadata=crop_left=6:crop_right=10:crop_top=68:crop_bottom=4 \
    hevc_cropped_all_sides.265

# A width that is no multiple of the CTU size
$FF -f lavfi -i "$SRC,scale=336:240" -frames:v 2 -c:v libx265 -pix_fmt yuv420p \
    hevc_partial_ctus.265

# HEVC 10-bit MKV
$FF -f lavfi -i "$SRC" -c:v libx265 -x265-params "bframes=2:keyint=25" \
    -pix_fmt yuv420p10le hevc_10bit.mkv

# HEVC raw elementary stream (Annex B)
$FF -f lavfi -i "$SRC" -c:v libx265 -x265-params "bframes=2:keyint=25:sao=1" \
    -pix_fmt yuv420p hevc_8bit.265

# HEVC with several slices per picture and SAO on luma and chroma
$FF -f lavfi -i "$SRC" -frames:v 10 -c:v libx265 \
    -x265-params "bframes=2:slices=4:sao=1" -pix_fmt yuv420p hevc_slices.265

# HEVC with cu_qp_delta_abs up to its limit of 26: flat blocks next to noise
$FF -f lavfi -i "$SRC,geq=lum='if(lt(mod(X,64),32),128,random(1)*255)':cb=128:cr=128" \
    -frames:v 2 -c:v libx265 -x265-params "aq-mode=1:aq-strength=3:qg-size=16" \
    -pix_fmt yuv420p hevc_large_qp_delta.265

# HEVC 4:4:4 with a chroma QP above 51 before the limit
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx265 -x265-params "qp=45" \
    -pix_fmt yuv444p hevc_444_high_qp.265

# HEVC with other scaling lists for each block size, prediction mode and plane
LISTS=$(mktemp)
level=8
for size in 4X4 8X8 16X16 32X32; do
    for mode in INTRA INTER; do
        for plane in LUMA CHROMAU CHROMAV; do
            [[ $size == 32X32 && $plane != LUMA ]] && continue
            level=$((level + 3))
            [[ $size == 4X4 ]] && count=16 || count=64
            printf '%s\n' "$mode${size}_$plane"
            for ((i = 0; i < count; i++)); do printf '%d,' $((level + 2 + i / 8)); done
            printf '\n%s\n%d,\n\n' "$mode${size}_${plane}_DC" "$level"
        done
    done
done >"$LISTS"
$FF -f lavfi -i "mandelbrot=size=320x240:rate=25" -frames:v 3 -c:v libx265 \
    -x265-params "qp=20:scaling-list=$LISTS" -pix_fmt yuv420p hevc_scaling_lists.265
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx265 \
    -x265-params "qp=32:scaling-list=$LISTS" -pix_fmt yuv444p hevc_scaling_lists_444.265
rm "$LISTS"

# HEVC with transform-skip blocks in inter pictures
$FF -f lavfi -i "$SRC" -frames:v 5 -c:v libx265 -x265-params "qp=34:tskip=1" \
    -pix_fmt yuv420p hevc_transform_skip.265

# HEVC with lossless coding units, and 10-bit without in-loop filters
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx265 -x265-params "lossless=1" \
    -pix_fmt yuv420p hevc_lossless.265
$FF -f lavfi -i "$SRC" -frames:v 3 -c:v libx265 \
    -x265-params "no-deblock=1:sao=0" -pix_fmt yuv420p10le hevc_10bit_unfiltered.265

# SEI messages from the encoders: HRD timing, HDR metadata, frame packing,
# decoded picture hashes and user data (1 s each)
SEI_SRC="testsrc2=size=320x240:rate=25:duration=1"
HDR="master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1)"
$FF -f lavfi -i "$SEI_SRC" -c:v libx264 -pix_fmt yuv420p \
    -x264-params "nal-hrd=vbr:vbv-bufsize=1000:vbv-maxrate=1000:pic-struct=1:frame-packing=3:${HDR/master-display/mastering-display}:cll=1000,400" \
    -bsf:v "h264_metadata=sei_user_data=a3c0b1d2-0000-4000-8000-0123456789ab+hello" \
    h264_sei.264
$FF -f lavfi -i "$SEI_SRC" -c:v libx265 -pix_fmt yuv420p \
    -x265-params "$HDR:max-cll=1000,400:hash=1:hrd=1:vbv-bufsize=1000:vbv-maxrate=1000:atc-sei=18:info=1" \
    hevc_sei.265

# HLS VOD playlist with fMP4 segments (init + 1 s media segments), the
# shape camera/cloud HLS uses
mkdir -p hls
$FF -f lavfi -i "$SRC" -c:v libx264 -profile:v high -bf 2 -g 25 \
    -pix_fmt yuv420p -f hls -hls_time 1 -hls_playlist_type vod \
    -hls_segment_type fmp4 -hls_fmp4_init_filename init.mp4 \
    -hls_segment_filename 'hls/segment-%d.m4s' hls/playlist.m3u8

# Reference YUV of the source (for metrics tests)
$FF -f lavfi -i "$SRC" -frames:v 15 -pix_fmt yuv420p ref_320x240_i420.yuv

ls -la *.mp4 *.mkv *.ts *.264 *.265 *.yuv hls
