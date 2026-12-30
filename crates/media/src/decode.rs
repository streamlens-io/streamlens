//! The analysis decoders behind one interface.

use streamlens_types::{
    Capture, Codec, CodingUnit, FrameAnalysis, PlanarImage, PredictionUnit, TransformUnit,
};

use crate::Error;

/// One decoded picture with its per-block analysis.
pub struct Picture {
    /// The tag passed with the access unit this picture was decoded from.
    pub tag: u32,
    pub image: PlanarImage,
    pub analysis: FrameAnalysis,
    /// The data had errors: parts of the picture are missing or replaced.
    pub is_damaged: bool,
}

/// The block lists of a [`FrameAnalysis`] while a decoder fills them. It
/// uses them again for each picture, and the picture gets a copy of the exact
/// size: hundreds of them stay in memory.
#[derive(Default)]
pub(crate) struct Arenas {
    pub cus: Vec<CodingUnit>,
    pub pus: Vec<PredictionUnit>,
    pub tus: Vec<TransformUnit>,
}

impl Arenas {
    pub fn clear(&mut self) {
        self.cus.clear();
        self.pus.clear();
        self.tus.clear();
    }
}

/// An analysis decoder, fed Annex B access units in decode order.
/// Pictures can come out in any order; a picture the decoder cannot produce
/// (e.g. a leading picture whose references precede the first keyframe fed)
/// is simply never output.
pub trait Decoder: Send {
    /// Decodes one access unit and appends every picture that became ready.
    fn decode(&mut self, au: &[u8], tag: u32, out: &mut Vec<Picture>) -> Result<(), Error>;

    /// Ends the input and appends every picture still held back. The
    /// decoder takes no more input afterwards.
    fn finish(&mut self, out: &mut Vec<Picture>) -> Result<(), Error>;
}

/// Opens the analysis decoder for `codec`. `capture` enables the costly parts
/// of the analysis.
pub fn open_decoder(codec: Codec, capture: Capture) -> Result<Box<dyn Decoder>, Error> {
    Ok(match codec {
        Codec::H264 => Box::new(crate::h264::H264Decoder::open(capture)?),
        Codec::H265 => Box::new(crate::h265::H265Decoder::open(capture)?),
    })
}
