//! Codec-agnostic access-unit analysis driven by the indexer.

use std::collections::BTreeMap;
use std::ops::Range;

use streamlens_types::FrameType;

use crate::bitread::FieldNode;
use crate::diag::Diagnostics;
use crate::nal::{payload_byte_to_rbsp_byte, rbsp_bit_to_payload_bit};

/// One NAL unit inside an access unit (Stream Viewer row).
#[derive(Debug, Clone)]
pub struct NalSummary {
    /// Offset of the start code within the AU buffer.
    pub offset: usize,
    /// Size including start code.
    pub size: usize,
    pub raw_type: u8,
    pub name: &'static str,
    pub is_vcl: bool,
    /// Not in the analyzed file: a parameter set inserted in front of a
    /// keyframe so a decode can start there.
    pub inserted: bool,
}

/// A reference picture in the decoded picture buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldPicture {
    Decoded {
        decode_index: u32,
        long_term: bool,
    },
    /// A picture that the stream refers to, or counts, but does not have;
    /// known by the value of this syntax element or variable.
    Missing {
        name: &'static str,
        value: i32,
    },
}

/// Everything the syntax layer learns about one access unit.
#[derive(Debug, Clone)]
pub struct AuSummary {
    /// The second field of the frame that the previous access unit started.
    /// Only `slice_count` and `nals` add to that frame.
    pub second_field: bool,
    pub frame_type: FrameType,
    pub is_idr: bool,
    /// Every picture before this one is output before it, whatever its POC:
    /// POC restarts here (IDR, H.264 MMCO 5, H.265 BLA or CRA after the end
    /// of a sequence).
    pub restarts_poc: bool,
    /// Random access point: IDR, CRA/BLA (H.265) or recovery point SEI.
    pub is_keyframe: bool,
    /// Picture that may need the GOP before its keyframe (undecodable when
    /// decode starts at that keyframe): H.265 RASL, or an H.264 picture
    /// before the recovery from a recovery point keyframe is complete.
    pub is_rasl: bool,
    /// The stream says not to show the picture (H.265 pic_output_flag 0).
    pub is_hidden: bool,
    /// Pictures before this one that are not output yet never will be
    /// (H.265 NoOutputOfPriorPicsFlag, C.5.2.2).
    pub discards_prior: bool,
    pub poc: i32,
    pub temporal_id: u8,
    /// SliceQPY of the first slice.
    pub slice_qp: i32,
    pub slice_count: u16,
    /// Decode-order indices of the reference pictures in L0/L1 of the first
    /// slice.
    pub ref_frames: [Vec<u32>; 2],
    /// The reference pictures in the decoded picture buffer while this
    /// picture is decoded.
    pub held: Box<[HeldPicture]>,
    pub nals: Vec<NalSummary>,
}

/// Stateful per-stream analyzer: feed access units in decode order.
///
/// Implementations keep parameter-set, POC and DPB state; one instance per
/// stream. New codecs plug in by implementing this trait.
pub trait AuAnalyzer: Send {
    /// Analyzes one Annex B access unit. Returns `None` when the AU contains
    /// no picture (parameter sets only). Malformed NALs are reported through
    /// `diags`, not errors; the analyzer recovers and continues.
    fn analyze(
        &mut self,
        decode_index: u32,
        au: &[u8],
        diags: &mut Diagnostics,
    ) -> Option<AuSummary>;

    /// Properties of the active sequence, once parameter sets were seen.
    fn stream_props(&self) -> Option<StreamProps> {
        None
    }

    /// Makes a keyframe AU decodable on its own: when it lacks in-band
    /// parameter sets, returns every parameter set seen so far and where to
    /// insert them (after a leading access unit delimiter), and updates
    /// `summary.nals` to the AU as it reads with them inserted. `None` when
    /// the AU needs no change.
    fn parameter_sets_to_insert(&self, au: &[u8], summary: &mut AuSummary) -> Option<Insertion>;

    /// Re-parses one AU with field recording for the Headers panel, using
    /// the parameter sets as they were at `decode_index`. Bit offsets in the trees are
    /// RBSP-relative to each NAL.
    fn record_au(&self, decode_index: u32, au: &[u8]) -> Vec<RecordedNal> {
        let _ = (decode_index, au);
        Vec::new()
    }
}

/// One NAL of an AU with its recorded syntax field tree.
#[derive(Debug, Clone)]
pub struct RecordedNal {
    pub name: &'static str,
    /// Start-code offset within the AU.
    pub offset: usize,
    /// Size including the start code.
    pub size: usize,
    /// Bytes of start code in front of the NAL.
    pub prefix: usize,
    /// Bytes of the NAL header.
    pub header: usize,
    pub is_vcl: bool,
    /// Not in the analyzed file; see [`NalSummary::inserted`].
    pub inserted: bool,
    pub tree: crate::bitread::FieldTree,
    /// Emulation prevention bytes, as positions after the start code.
    pub emulation_prevention: Vec<u32>,
    /// Parse error, if the NAL could not be fully parsed (tree holds the
    /// fields read up to the error).
    pub error: Option<String>,
}

/// Byte positions here count from the NAL header, after the start code.
impl RecordedNal {
    /// The node at `path`: the position at each level of the tree.
    pub fn field(&self, path: &[usize]) -> Option<&FieldNode> {
        let (&root, rest) = path.split_first()?;
        let root = self.tree.roots.get(root)?;
        rest.iter().try_fold(root, |node, &i| node.children.get(i))
    }

    /// The bytes that hold bits of `field`, with the emulation prevention
    /// bytes between them. Empty for a field that is not in the stream.
    pub fn bytes_of(&self, field: &FieldNode) -> Range<usize> {
        let byte = |bit| (rbsp_bit_to_payload_bit(bit, &self.emulation_prevention) / 8) as usize;
        let start = byte(field.bit_offset);
        match field.bit_len() {
            0 => start..start,
            len => start..byte(field.bit_offset + len - 1) + 1,
        }
    }

    /// Path of the first field with bits in this byte.
    pub fn field_at(&self, byte: usize) -> Option<Vec<usize>> {
        fn find(nodes: &[FieldNode], bits: &Range<u32>) -> Option<Vec<usize>> {
            nodes.iter().enumerate().find_map(|(i, node)| {
                let end = node.bit_offset + node.bit_len();
                let is_hit = node.bit_len() > 0 && node.bit_offset < bits.end && end > bits.start;
                let mut path = match is_hit {
                    true => Vec::new(),
                    false => find(&node.children, bits)?,
                };
                path.insert(0, i);
                Some(path)
            })
        }
        let start = payload_byte_to_rbsp_byte(byte as u32, &self.emulation_prevention)? * 8;
        find(&self.tree.roots, &(start..start + 8))
    }

    /// Bytes from the NAL header to the end of the last field.
    pub fn parsed_bytes(&self) -> usize {
        let mut nodes = &self.tree.roots;
        let mut end = 0;
        while let Some(last) = nodes.last() {
            end = last.bit_offset + last.bit_len();
            nodes = &last.children;
        }
        let last_bit = end.saturating_sub(1);
        (rbsp_bit_to_payload_bit(last_bit, &self.emulation_prevention) / 8) as usize + 1
    }
}

/// Stream-level properties from the active parameter sets.
#[derive(Debug, Clone, Default)]
pub struct StreamProps {
    pub profile: String,
    pub level: String,
    pub tier: Option<String>,
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub chroma_format: String,
    pub frame_rate: Option<(u32, u32)>,
    pub full_range: bool,
    pub matrix_coefficients: Option<u8>,
}

/// The values of something that changes along the stream, each with the
/// decode index from which it is valid.
pub(crate) struct Versions<T>(Vec<(u32, T)>);

impl<T> Default for Versions<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: PartialEq> Versions<T> {
    pub fn set(&mut self, decode_index: u32, value: T) {
        if self.latest() == Some(&value) {
            return;
        }
        if self.0.last().is_some_and(|(from, _)| *from == decode_index) {
            self.0.pop();
        }
        self.0.push((decode_index, value));
    }

    pub fn latest(&self) -> Option<&T> {
        self.0.last().map(|(_, value)| value)
    }

    pub fn at(&self, decode_index: u32) -> Option<&T> {
        let after = self.0.partition_point(|(from, _)| *from <= decode_index);
        self.0.get(after.saturating_sub(1)).map(|(_, value)| value)
    }
}

/// Raw parameter-set NALs seen so far, for re-insertion before keyframes.
/// Keyed by (NAL type, id): ascending NAL type is also the required order
/// (H.264 SPS 7 < PPS 8; H.265 VPS 32 < SPS 33 < PPS 34).
#[derive(Default)]
pub(crate) struct ParameterSetStore {
    nals: BTreeMap<(u8, u32), Vec<u8>>,
}

impl ParameterSetStore {
    pub fn insert(&mut self, raw_type: u8, id: u32, nal: &[u8]) {
        self.nals.insert((raw_type, id), nal.to_vec());
    }

    /// See [`AuAnalyzer::parameter_sets_to_insert`]. `required` lists the
    /// parameter-set NAL types a standalone keyframe needs; `describe`
    /// gives the name and VCL flag of a NAL type.
    pub fn splice(
        &self,
        au: &[u8],
        summary: &mut AuSummary,
        required: &[u8],
        aud_type: u8,
        describe: impl Fn(u8) -> (&'static str, bool),
    ) -> Option<Insertion> {
        if !summary.is_keyframe
            || self.nals.is_empty()
            || required
                .iter()
                .all(|t| summary.nals.iter().any(|n| n.raw_type == *t))
        {
            return None;
        }
        let at = summary
            .nals
            .first()
            .filter(|n| n.raw_type == aud_type)
            .map_or(0, |n| n.offset + n.size)
            .min(au.len());

        let mut block = Vec::new();
        let mut inserted = Vec::with_capacity(self.nals.len());
        for (&(raw_type, _), nal) in &self.nals {
            let (name, is_vcl) = describe(raw_type);
            inserted.push(NalSummary {
                offset: at + block.len(),
                size: 4 + nal.len(),
                raw_type,
                name,
                is_vcl,
                inserted: true,
            });
            block.extend_from_slice(&[0, 0, 0, 1]);
            block.extend_from_slice(nal);
        }

        let split = summary.nals.partition_point(|n| n.offset < at);
        for n in &mut summary.nals[split..] {
            n.offset += block.len();
        }
        summary.nals.splice(split..split, inserted);
        Some(Insertion { at, bytes: block })
    }
}

/// Bytes to insert into an access unit at byte offset `at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insertion {
    pub at: usize,
    pub bytes: Vec<u8>,
}

impl Insertion {
    /// `au` with the bytes inserted.
    pub fn apply(&self, au: &[u8]) -> Vec<u8> {
        splice_at(au, self.at, &self.bytes)
    }
}

/// `au` with `bytes` inserted at `at` (clamped to the AU length).
pub fn splice_at(au: &[u8], at: usize, bytes: &[u8]) -> Vec<u8> {
    let at = at.min(au.len());
    let mut out = Vec::with_capacity(au.len() + bytes.len());
    out.extend_from_slice(&au[..at]);
    out.extend_from_slice(bytes);
    out.extend_from_slice(&au[at..]);
    out
}
