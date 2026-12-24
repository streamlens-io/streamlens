//! Picture order count computation (8.3.1), HEVC.
//!
//! POC = PicOrderCntMsb + slice_pic_order_cnt_lsb.
//! PicOrderCntMsb is derived from the previous Tid0 picture.
//! For IRAP with NoRaslOutputFlag, msb resets to 0.

#[derive(Debug, Default)]
pub struct PocState {
    /// POC MSB of the previous temporal-id-0, non-RASL, non-RADL picture.
    prev_poc_msb: i32,
    /// POC LSB of that same picture.
    prev_poc_lsb: i32,
}

impl PocState {
    /// Compute PicOrderCntVal for a picture given its slice header LSB.
    ///
    /// `no_rasl_output` is NoRaslOutputFlag: the picture is an IRAP picture
    /// that starts a new coded video sequence.
    pub fn compute(&mut self, no_rasl_output: bool, poc_lsb: u32, log2_max_poc_lsb: u8) -> i32 {
        let max_poc_lsb = 1i32 << log2_max_poc_lsb;
        let lsb = poc_lsb as i32;

        if no_rasl_output {
            // MSB is 0; the LSB of an IDR picture is inferred to be 0.
            return lsb;
        }

        // Normal MSB derivation (8.3.1).
        let msb = if lsb < self.prev_poc_lsb && self.prev_poc_lsb - lsb >= max_poc_lsb / 2 {
            self.prev_poc_msb + max_poc_lsb
        } else if lsb > self.prev_poc_lsb && lsb - self.prev_poc_lsb > max_poc_lsb / 2 {
            self.prev_poc_msb - max_poc_lsb
        } else {
            self.prev_poc_msb
        };
        msb + lsb
    }

    /// Call after compute() for pictures that qualify as prevTid0Pic:
    /// temporal_id==0, not RASL, not RADL, not sub-layer non-reference.
    pub fn update_prev_tid0(&mut self, poc: i32, poc_lsb: u32, log2_max_poc_lsb: u8) {
        let max_poc_lsb = 1i32 << log2_max_poc_lsb;
        let lsb = poc_lsb as i32;
        let msb = poc - lsb;
        // msb is already aligned; store so next picture can derive from it.
        // However if we crossed the boundary msb is already adjusted.
        // Simply store msb = poc & ~(max_poc_lsb-1) = poc - lsb.
        self.prev_poc_msb = poc - lsb;
        // Re-derive clean: msb * max_poc_lsb is what was added.
        // Actually the cleanest: prev_poc_msb = poc - (poc % max_poc_lsb) but
        // poc % max_poc_lsb is not always lsb (negative poc).
        // Use the simpler formula:
        self.prev_poc_msb = (poc / max_poc_lsb) * max_poc_lsb;
        self.prev_poc_lsb = msb.rem_euclid(max_poc_lsb);
        // Actually spec stores PicOrderCntMsb of prevTid0Pic:
        self.prev_poc_lsb = lsb;
        self.prev_poc_msb = poc - lsb;
    }
}
