//! Indexing pass against the committed fixtures, across containers.

mod h264_writer;

use streamlens_core::{goto, HeldPicture, Indexer, Session, Severity};
use streamlens_types::{Codec, FrameType};

fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures")).join(name)
}

fn index(name: &str) -> streamlens_core::StreamIndex {
    let mut called = false;
    let (idx, _analyzer) = Indexer
        .index(fixture(name), |_| called = true)
        .unwrap_or_else(|e| panic!("indexing {name}: {e}"));
    assert!(called, "progress callback never fired");
    idx
}

fn assert_h264_fixture_shape(idx: &streamlens_core::StreamIndex, container: &str) {
    assert_eq!(idx.codec, Codec::H264, "{container}");
    assert_eq!(idx.frames.len(), 75, "{container}: 3 s @ 25 fps");
    assert_eq!(idx.info.width, 320);
    assert_eq!(idx.info.height, 240);
    assert_eq!(idx.info.profile, "High");
    assert_eq!(idx.info.frame_rate.map(|(n, d)| n / d), Some(25));

    let f0 = &idx.frames[0];
    assert_eq!(f0.frame_type, FrameType::I);
    assert!(f0.is_idr && f0.is_keyframe);
    assert!(idx.frames.iter().any(|f| f.frame_type == FrameType::B));

    // Every frame has its own packet in the file.
    let offsets: std::collections::HashSet<u64> =
        idx.frames.iter().map(|f| f.file_offset).collect();
    assert_eq!(offsets.len(), idx.frames.len());
    assert_eq!(
        idx.video_bytes,
        idx.frames.iter().map(|f| f.size_bytes as u64).sum::<u64>()
    );

    // Display order is a permutation and differs from decode order (B-frames).
    let mut disp: Vec<u32> = idx.frames.iter().map(|f| f.display_index).collect();
    disp.sort_unstable();
    assert_eq!(disp, (0..75).collect::<Vec<u32>>());
    assert!(
        idx.frames.iter().any(|f| f.display_index != f.decode_index),
        "B-frames must reorder"
    );

    // PTS in display order is strictly increasing.
    let order = idx.display_to_decode.clone();
    let pts: Vec<i64> = order
        .iter()
        .filter_map(|&i| idx.frames[i as usize].pts)
        .collect();
    assert!(
        pts.windows(2).all(|w| w[0] < w[1]),
        "{container}: PTS order"
    );
}

#[test]
fn indexes_h264_mp4() {
    let idx = index("h264_prog.mp4");
    assert_h264_fixture_shape(&idx, "mp4");
}

#[test]
fn indexes_h264_ts() {
    let idx = index("h264.ts");
    // TS fixture is Main profile, no slices=2, otherwise same content.
    assert_eq!(idx.codec, Codec::H264);
    assert_eq!(idx.frames.len(), 75);
    assert_eq!(idx.info.profile, "Main");
    assert!(idx.frames[0].is_idr);
}

#[test]
fn indexes_h264_raw_es() {
    let idx = index("h264_prog.264");
    assert_h264_fixture_shape(&idx, "raw ES");
    assert_eq!(idx.frames[0].slice_count, 2, "x264 -slices 2");
}

/// Frame sizes and offsets describe the analyzed file: for containers they
/// must equal the packet sizes and positions ffprobe reports, whatever is
/// added for decoding (parameter sets in front of keyframes, start codes for
/// length-prefixed samples).
#[test]
fn frame_sizes_and_offsets_match_ffprobe() {
    for name in [
        "h264_prog.mp4",
        "h264.ts",
        "h264_opengop.ts",
        "hevc_8bit.mp4",
        "hevc_10bit.mkv",
    ] {
        let out = std::process::Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0"])
            .args(["-show_entries", "packet=size,pos", "-of", "csv=p=0"])
            .arg(fixture(name))
            .output()
            .expect("ffprobe available");
        assert!(out.status.success(), "ffprobe failed on {name}");
        let expected: Vec<(u32, u64)> = String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| {
                // MPEG-TS rows carry a trailing (side data) field.
                let mut fields = l.split(',');
                let size = fields.next().unwrap().parse().unwrap();
                let pos = fields.next().unwrap().parse().unwrap();
                (size, pos)
            })
            .collect();
        let idx = Indexer.index(fixture(name), |_| {}).unwrap().0;
        let actual: Vec<(u32, u64)> = idx
            .frames
            .iter()
            .map(|f| (f.size_bytes, f.file_offset))
            .collect();
        assert_eq!(actual, expected, "{name}");
    }
}

/// In raw Annex B the frame boundaries come from the parser, and FFmpeg
/// versions place a 4-byte start code's leading zero on different sides
/// (ffprobe 6.1 vs 8.1), so ffprobe is no stable reference there. Exact
/// either way: the frames tile the whole file, in order, without gaps.
#[test]
fn raw_es_frames_tile_the_file() {
    for name in ["h264_prog.264", "h264_interlaced.264", "hevc_8bit.265"] {
        let file_size = std::fs::metadata(fixture(name)).unwrap().len();
        let idx = Indexer.index(fixture(name), |_| {}).unwrap().0;
        let mut expect = 0u64;
        for f in idx.frames.iter() {
            assert_eq!(f.file_offset, expect, "{name}: frame {}", f.decode_index);
            expect += f.size_bytes as u64;
        }
        assert_eq!(expect, file_size, "{name}");
    }
}

/// After MMCO 5 the POC starts at 0 again, so the POCs before and after it
/// do not compare.
#[test]
fn h264_mmco5_starts_a_new_display_period() {
    use h264_writer::Picture;
    let pictures = [
        (
            0,
            Picture {
                idr: true,
                reference: true,
                ..Default::default()
            },
        ),
        (
            2,
            Picture {
                reference: true,
                frame_num: 1,
                poc_lsb: 4,
                ..Default::default()
            },
        ),
        (
            1,
            Picture {
                frame_num: 2,
                poc_lsb: 2,
                ..Default::default()
            },
        ),
        (
            3,
            Picture {
                reference: true,
                frame_num: 2,
                poc_lsb: 8,
                mmcos: &[5],
                ..Default::default()
            },
        ),
        (
            5,
            Picture {
                reference: true,
                frame_num: 1,
                poc_lsb: 4,
                ..Default::default()
            },
        ),
        (
            4,
            Picture {
                frame_num: 2,
                poc_lsb: 2,
                ..Default::default()
            },
        ),
    ];
    let mut stream = h264_writer::parameter_sets(false);
    for (_, picture) in pictures {
        stream.extend(h264_writer::picture(Picture {
            value: 16,
            ..picture
        }));
    }
    let path = std::env::temp_dir().join(format!("streamlens-mmco5-{}.264", std::process::id()));
    std::fs::write(&path, stream).unwrap();
    let index = Indexer.index(&*path, |_| {});
    std::fs::remove_file(&path).unwrap();

    let frames = index.expect("index").0.frames;
    let order: Vec<u32> = frames.iter().map(|f| f.display_index).collect();
    assert_eq!(order, pictures.map(|(display_index, _)| display_index));
    let pocs: Vec<i32> = frames.iter().map(|f| f.poc).collect();
    assert_eq!(pocs, [0, 4, 2, 0, 4, 2]);
}

/// The picture with frame_num 3 is lost; the one with frame_num 1 is a
/// long-term picture (MMCO 4 and 6).
#[test]
fn h264_references_with_a_lost_and_a_long_term_picture() {
    use h264_writer::Picture;
    let mut stream = h264_writer::parameter_sets(false);
    for (frame_num, mmcos) in [(0, &[][..]), (1, &[4, 1, 6, 0]), (2, &[]), (4, &[])] {
        stream.extend(h264_writer::picture(Picture {
            idr: frame_num == 0,
            reference: true,
            frame_num,
            poc_lsb: 2 * frame_num,
            mmcos,
            value: 16,
            ..Default::default()
        }));
    }
    let path = std::env::temp_dir().join(format!("streamlens-refs-{}.264", std::process::id()));
    std::fs::write(&path, stream).unwrap();
    let index = Indexer.index(&*path, |_| {});
    std::fs::remove_file(&path).unwrap();
    let index = index.expect("index").0;

    let picture = |decode_index, long_term| HeldPicture::Decoded {
        decode_index,
        long_term,
    };
    let lost = HeldPicture::Missing {
        name: "frame_num",
        value: 3,
    };
    let held: Vec<&[HeldPicture]> = index.analysis.iter().map(|a| &*a.held).collect();
    let expected: [&[HeldPicture]; 4] = [
        &[],
        &[picture(0, false)],
        // Two places (max_num_ref_frames): the new ones evict picture 0, then 2.
        &[picture(0, false), picture(1, true)],
        &[picture(1, true), lost],
    ];
    assert_eq!(held, expected);
    let problems: Vec<_> = index.diagnostics.iter().collect();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].decode_index, 3);
    assert!(problems[0].message.starts_with("frame_num jumps to 4: 1 "));
}

/// In raw H.264 each field is an access unit of its own; two of them make a
/// frame.
#[test]
fn h264_field_pairs_are_one_frame() {
    use h264_writer::Picture;
    let field = |bottom, frame_num, poc_lsb| Picture {
        reference: true,
        bottom_field: Some(bottom),
        frame_num,
        poc_lsb,
        ..Default::default()
    };
    let fields = [
        Picture {
            idr: true,
            value: 20,
            ..field(false, 0, 0)
        },
        Picture {
            value: 30,
            ..field(true, 0, 1)
        },
        Picture {
            value: 40,
            ..field(false, 1, 2)
        },
        Picture {
            value: 50,
            ..field(true, 1, 3)
        },
        // References: the top field of frame 1, its bottom field and the
        // top field of frame 0.
        Picture {
            refs: 3,
            ..field(false, 2, 4)
        },
        // The first reference is the bottom field of frame 1.
        Picture {
            refs: 2,
            ..field(true, 2, 5)
        },
        Picture {
            refs: 2,
            reference: false,
            ..field(false, 3, 6)
        },
        Picture {
            refs: 1,
            reference: false,
            ..field(true, 3, 7)
        },
    ];
    let units: Vec<Vec<u8>> = fields.into_iter().map(h264_writer::picture).collect();
    let stream = [vec![h264_writer::parameter_sets(true)], units.clone()]
        .concat()
        .concat();
    let path = std::env::temp_dir().join(format!("streamlens-fields-{}.264", std::process::id()));
    std::fs::write(&path, &stream).unwrap();
    let mut session = streamlens_core::Session::open(&path, |_| {}).expect("open");
    let index = session.index();

    assert_eq!(index.frames.len(), 4);
    let sizes: Vec<u64> = index.frames.iter().map(|f| f.size_bytes as u64).collect();
    let offsets: Vec<u64> = index.frames.iter().map(|f| f.file_offset).collect();
    let ends: Vec<u64> = sizes.iter().zip(&offsets).map(|(s, o)| s + o).collect();
    assert_eq!(offsets[0], 0);
    assert_eq!(ends[..3], offsets[1..]);
    assert_eq!(ends[3], stream.len() as u64);
    assert!(index.frames.iter().all(|f| f.slice_count == 2));
    let refs: Vec<&[u32]> = index.frames.iter().map(|f| &*f.ref_frames[0]).collect();
    assert_eq!(refs, [&[][..], &[], &[1, 0], &[2]]);

    // Backwards, so that every frame needs a seek.
    for (i, rows) in [(20, 30), (40, 50), (40, 50), (40, 50)]
        .into_iter()
        .enumerate()
        .rev()
    {
        let frame = session.frame(i as u32).expect("frame");
        let luma = &frame.image.planes[0];
        assert_eq!((luma[0], luma[32]), rows, "frame {i}");

        let nals = session.headers(i as u32).expect("headers").nals;
        let summary: Vec<_> = index.analysis[i]
            .nals
            .iter()
            .map(|n| (n.offset, n.size))
            .collect();
        let read: Vec<_> = nals.iter().map(|n| (n.offset, n.size)).collect();
        assert_eq!(read, summary, "frame {i}");
        assert_eq!(read.len(), if i == 0 { 4 } else { 2 });
    }
    // Windows refuses while the decoder thread has the file open.
    std::fs::remove_file(&path).ok();
}

/// The second part of these streams starts with an open GOP and a POC that the
/// first part has too. All its pictures come after the first part.
#[test]
fn h265_spliced_streams_keep_the_display_order() {
    let stream = std::fs::read(fixture("hevc_8bit.265")).unwrap();
    let frames: Vec<_> = index("hevc_8bit.265").frames.iter().cloned().collect();
    let cut = 1 + frames[1..].iter().position(|f| f.is_keyframe).unwrap();
    let mut expected: Vec<u32> = frames.iter().map(|f| f.display_index).collect();
    let first = *expected[cut..].iter().min().unwrap();
    expected.extend_from_within(cut..);
    for display_index in &mut expected[frames.len()..] {
        *display_index += frames.len() as u32 - first;
    }

    let tail = &stream[frames[cut].file_offset as usize..];
    let cra = tail
        .windows(4)
        .position(|w| w == [0, 0, 1, 21 << 1])
        .unwrap()
        + 3;
    let mut bla = tail.to_vec();
    bla[cra] = 16 << 1; // BLA_W_LP
    let mut after_eos = vec![0, 0, 0, 1, 36 << 1, 1]; // end of sequence
    after_eos.extend(tail);

    for (name, tail) in [("bla", bla), ("eos", after_eos)] {
        let file = format!("streamlens-{name}-{}.265", std::process::id());
        let path = std::env::temp_dir().join(file);
        std::fs::write(&path, [&stream[..], &tail].concat()).unwrap();
        let index = Indexer.index(&*path, |_| {});
        std::fs::remove_file(&path).unwrap();
        let frames = index.expect("index").0.frames;
        let order: Vec<u32> = frames.iter().map(|f| f.display_index).collect();
        assert_eq!(order, expected, "{name}");
    }
}

/// A download that stopped: the last sample is not complete.
#[test]
fn indexes_the_frames_of_a_cut_off_mp4() {
    let path = std::env::temp_dir().join(format!("streamlens-cut-{}.mp4", std::process::id()));
    let status = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(fixture("h264_prog.mp4"))
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(&path)
        .status()
        .expect("ffmpeg available");
    assert!(status.success());
    let last = Indexer.index(&*path, |_| {}).unwrap().0.frames[40].clone();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(last.file_offset + 10).unwrap();
    let index = Indexer.index(&*path, |_| {});
    std::fs::remove_file(&path).unwrap();

    let index = index.expect("index").0;
    assert_eq!(index.frames.len(), 40);
    let last = index.diagnostics.last().expect("the damage is reported");
    assert_eq!(last.decode_index, 39, "the last frame there is");
}

/// A cut without a new encode keeps the frames from the keyframe on and
/// trims them with an edit list.
#[test]
fn a_time_does_not_find_a_trimmed_frame() {
    let path = std::env::temp_dir().join(format!("streamlens-trim-{}.mp4", std::process::id()));
    let status = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-ss", "1.5", "-i"])
        .arg(fixture("h264_prog.mp4"))
        .args(["-c", "copy"])
        .arg(&path)
        .status()
        .expect("ffmpeg available");
    assert!(status.success());
    let index = Indexer.index(&*path, |_| {});
    std::fs::remove_file(&path).unwrap();

    let index = index.expect("index").0;
    assert_eq!(index.frames.len(), 50, "from the keyframe at 1 s");
    let trimmed = index.frames.iter().filter(|f| f.is_trimmed).count();
    assert!((12..=13).contains(&trimmed), "{trimmed}");
    assert_eq!(index.shown().count(), 50 - trimmed);
    let first = index.shown().next().unwrap().decode_index;
    let start = goto::resolve(&index, goto::Target::Time(0));
    assert_eq!(start, Ok(goto::Resolved::Frame(first)));
    assert_eq!(index.diagnostics.len(), 0);
}

/// Matroska reads a cut-off file like a short one.
#[test]
fn reports_that_the_end_of_an_mkv_is_missing() {
    assert_eq!(index("hevc_10bit.mkv").diagnostics.len(), 0);
    let data = std::fs::read(fixture("hevc_10bit.mkv")).unwrap();
    let path = std::env::temp_dir().join(format!("streamlens-cut-{}.mkv", std::process::id()));
    std::fs::write(&path, &data[..data.len() / 2]).unwrap();
    let index = Indexer.index(&*path, |_| {});
    std::fs::remove_file(&path).unwrap();

    let index = index.expect("index").0;
    let last = index.diagnostics.last().expect("the damage is reported");
    assert_eq!(last.decode_index, index.frames.len() as u32 - 1);
    let start = "the video ends 1.";
    assert!(last.message.starts_with(start), "{}", last.message);
}

/// Serves `data` over HTTP but closes each connection after `limit` bytes of
/// it. Returns the URL.
fn serve_with_lost_connection(data: Vec<u8>, limit: usize, name: &str) -> String {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/{name}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut start = 0;
            for line in BufReader::new(&stream).lines().map_while(Result::ok) {
                let line = line.to_lowercase();
                if let Some(range) = line.strip_prefix("range: bytes=") {
                    start = range.split('-').next().unwrap().parse().unwrap();
                }
                if line.is_empty() {
                    break;
                }
            }
            let (last, size, rest) = (data.len() - 1, data.len(), data.len() - start);
            let head = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{last}/{size}\r\n\
                 Content-Length: {rest}\r\nConnection: close\r\n\r\n"
            );
            let body = &data[start.min(limit)..limit];
            // The client closes the connection when it seeks.
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    url
}

#[test]
fn a_read_error_keeps_the_frames_before_it() {
    let data = std::fs::read(fixture("h264.ts")).unwrap();
    let limit = data.len() * 6 / 10;
    let url = serve_with_lost_connection(data, limit, "a.ts");
    let source = streamlens_core::Source::parse(&url);

    let (blocking, _) = Indexer.index(source.clone(), |_| {}).unwrap();
    let mut session = Session::open_progressive(&source, None, |_| {}, |_| {}).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !session.index().complete {
        assert!(std::time::Instant::now() < deadline, "never complete");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for index in [&blocking, &*session.index()] {
        let n = index.frames.len() as u32;
        assert!((40..50).contains(&n), "{n} frames");
        let error = index
            .diagnostics
            .iter()
            .find(|d| d.message.contains("could not be read further"))
            .expect("the error is reported");
        assert_eq!(
            (error.severity, error.decode_index),
            (Severity::Error, n - 1)
        );
    }
    // The frames before the error have a picture.
    let n = session.index().frames.len() as u32;
    for i in 0..n - 1 {
        session
            .frame(i)
            .unwrap_or_else(|e| panic!("frame {i}: {e}"));
    }
}

#[test]
fn reads_the_colors_of_the_stream() {
    for (name, bsf, format) in [
        ("h264_prog.264", "h264_metadata", "h264"),
        ("hevc_8bit.265", "hevc_metadata", "hevc"),
    ] {
        let info = |path: &std::path::Path| {
            let index = streamlens_core::Session::open(path, |_| {})
                .unwrap()
                .index();
            (index.info.full_range, index.info.matrix_coefficients)
        };
        assert_eq!(info(&fixture(name)), (false, None), "{name}");

        let path =
            std::env::temp_dir().join(format!("streamlens-colors-{}.{format}", std::process::id()));
        let status = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-i"])
            .arg(fixture(name))
            .args(["-c", "copy", "-bsf:v"])
            .arg(format!(
                "{bsf}=video_full_range_flag=1:matrix_coefficients=5"
            ))
            .args(["-f", format])
            .arg(&path)
            .status()
            .expect("ffmpeg available");
        assert!(status.success());
        assert_eq!(info(&path), (true, Some(5)), "{name}");
        std::fs::remove_file(&path).ok();
    }
}

/// The lower POC of the fields of an IDR picture is 0 (8.2.1); here the
/// bottom field comes first.
#[test]
fn h264_frames_have_the_poc_of_their_first_field() {
    for name in ["h264_interlaced.264", "h264_mbaff.264"] {
        let index = Indexer.index(&*fixture(name), |_| {}).unwrap().0;
        let idrs = index.frames.iter().filter(|f| f.is_idr);
        let pocs: Vec<i32> = idrs.map(|f| f.poc).collect();
        assert!(
            !pocs.is_empty() && pocs.iter().all(|&p| p == 0),
            "{name}: {pocs:?}"
        );
    }
}

/// Without its second keyframe the POC falls, and nothing says why.
#[test]
fn a_lost_keyframe_does_not_mix_the_frames_around_it() {
    const PACKET: usize = 188;
    // With the second one, too few pictures are out of order to be sure
    // without the timestamps.
    for (packets, count, keys) in [(200..260, 70, 2), (200..300, 66, 2)] {
        let mut data = std::fs::read(fixture("h264.ts")).unwrap();
        data.drain(packets.start * PACKET..packets.end * PACKET);
        let path = std::env::temp_dir().join(format!("streamlens-lost-{}.ts", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let (cut, _) = Indexer.index(&path, |_| {}).unwrap();
        std::fs::remove_file(&path).ok();

        let keyframes = cut.frames.iter().filter(|f| f.is_keyframe).count();
        assert_eq!((cut.frames.len(), keyframes), (count, keys));
        let times: Vec<_> = cut.shown().map(|f| f.pts.unwrap()).collect();
        assert!(times.is_sorted(), "{packets:?}: {times:?}");
    }
}
