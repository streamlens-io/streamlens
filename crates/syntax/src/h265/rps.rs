//! HEVC reference picture set / DPB management (8.3.2 / 8.3.4).
//!
//! Analysis-level approximation: tracks DPB entries by POC; no actual decoded
//! sample storage. Reference lists are built from the ShortTermRefPicSet and
//! LT entries of each slice header.

use crate::analyzer::HeldPicture;
use crate::h265::slice::{LtEntry, SliceType};
use crate::h265::sps::ShortTermRefPicSet;
use crate::h265::NalType;

#[derive(Debug, Clone)]
struct Pic {
    decode_index: u32,
    poc: i32,
}

#[derive(Debug, Default)]
pub struct Dpb {
    pics: Vec<Pic>,
    decode_index: u32,
}

/// What a picture can refer to.
pub struct References {
    /// Decode indices of L0 and L1.
    pub lists: [Vec<u32>; 2],
    /// The pictures of the reference picture set; the missing ones only when
    /// the picture itself uses them.
    pub held: Box<[HeldPicture]>,
}

/// Reference picture sets derived for one picture (8.3.2).
struct RefPicSets {
    /// Short-term, before current: POCs in RefPicSetStCurrBefore.
    st_curr_before: Vec<i32>,
    /// Short-term, after current: POCs in RefPicSetStCurrAfter.
    st_curr_after: Vec<i32>,
    /// Short-term following (not used by current): for DPB retention.
    st_foll: Vec<i32>,
    /// Long-term used by current; `None` when the DPB has no such picture.
    lt_curr: Vec<Option<i32>>,
    /// Long-term following: for DPB retention.
    lt_foll: Vec<i32>,
}

impl Dpb {
    /// No picture is a reference after the end of a sequence.
    pub fn clear(&mut self) {
        self.pics.clear();
    }

    /// Compute the reference picture sets for the current picture (8.3.2),
    /// update DPB, and build ref lists L0/L1.
    #[allow(clippy::too_many_arguments)]
    pub fn process(
        &mut self,
        nal_type: NalType,
        poc: i32,
        rps: &ShortTermRefPicSet,
        lt_entries: &[LtEntry],
        slice_type: SliceType,
        num_ref_idx_active: &[u32; 2],
        ref_pic_list_mod: &[Vec<u32>; 2],
        sps_max_dec_pic_buffering: u32,
        log2_max_poc_lsb: u8,
    ) -> References {
        // Index of the picture being processed; bump only after storing it
        // (incrementing first shifted every stored index by one, so each
        // frame appeared to reference itself).
        let di = self.decode_index;
        self.decode_index += 1;

        // IDR / BLA clears DPB (8.3.1).
        if nal_type.is_idr()
            || matches!(
                nal_type,
                NalType::BlaWLp | NalType::BlaWRadl | NalType::BlaNLp
            )
        {
            self.pics.clear();
        }

        // Build reference picture sets (8.3.2).
        let sets = self.derive_rps(poc, rps, lt_entries, log2_max_poc_lsb);

        // Build default ref lists (8.3.4).
        let lists = self.build_ref_lists(&sets, slice_type, num_ref_idx_active, ref_pic_list_mod);

        // Remove pictures not in any reference set (8.3.2 "no longer needed").
        self.evict(&sets, sps_max_dec_pic_buffering);
        let held = self.held(&sets, lt_entries);

        // Add current picture to DPB as short-term reference.
        // (For sub-layer non-ref _N types, the picture is still stored for
        //  DPB management but won't be referenced across sub-layers.)
        self.pics.push(Pic {
            decode_index: di,
            poc,
        });

        References { lists, held }
    }

    fn held(&self, sets: &RefPicSets, lt_entries: &[LtEntry]) -> Box<[HeldPicture]> {
        let is_long_term = |poc| sets.lt_curr.contains(&Some(poc)) || sets.lt_foll.contains(&poc);
        let decoded = self.pics.iter().map(|p| HeldPicture::Decoded {
            decode_index: p.decode_index,
            long_term: is_long_term(p.poc),
        });
        let short_term = sets.st_curr_before.iter().chain(&sets.st_curr_after);
        let short_term = short_term.map(|&poc| (Some(poc), 0));
        let long_term = lt_entries.iter().filter(|e| e.used_by_curr);
        let long_term = sets.lt_curr.iter().copied().zip(long_term);
        let missing = short_term
            .chain(long_term.map(|(poc, e)| (poc, e.poc_lsb as i32)))
            .filter(|(poc, _)| !self.pics.iter().any(|p| Some(p.poc) == *poc))
            .map(|(poc, lsb)| match poc {
                Some(value) => HeldPicture::Missing {
                    name: "PicOrderCntVal",
                    value,
                },
                None => HeldPicture::Missing {
                    name: "slice_pic_order_cnt_lsb",
                    value: lsb,
                },
            });
        decoded.chain(missing).collect()
    }

    fn derive_rps(
        &self,
        current_poc: i32,
        rps: &ShortTermRefPicSet,
        lt_entries: &[LtEntry],
        log2_max_poc_lsb: u8,
    ) -> RefPicSets {
        let max_poc_lsb = 1i32 << log2_max_poc_lsb;

        // StCurrBefore: delta_poc_s0 entries used_by_curr.
        let st_curr_before: Vec<i32> = rps
            .delta_poc_s0
            .iter()
            .zip(&rps.used_by_curr_s0)
            .filter(|&(_, &u)| u)
            .map(|(&d, _)| current_poc + d)
            .collect();

        // StCurrAfter: delta_poc_s1 entries used_by_curr.
        let st_curr_after: Vec<i32> = rps
            .delta_poc_s1
            .iter()
            .zip(&rps.used_by_curr_s1)
            .filter(|&(_, &u)| u)
            .map(|(&d, _)| current_poc + d)
            .collect();

        // StFoll: not used_by_curr entries (kept for inter-layer or future refs).
        let mut st_foll: Vec<i32> = rps
            .delta_poc_s0
            .iter()
            .zip(&rps.used_by_curr_s0)
            .filter(|&(_, &u)| !u)
            .map(|(&d, _)| current_poc + d)
            .collect();
        st_foll.extend(
            rps.delta_poc_s1
                .iter()
                .zip(&rps.used_by_curr_s1)
                .filter(|&(_, &u)| !u)
                .map(|(&d, _)| current_poc + d),
        );

        // Long-term entries with only the POC LSB name the picture in the DPB
        // that has it.
        let lt_poc = |e: &LtEntry| {
            let lsb = e.poc_lsb as i32;
            if e.delta_poc_msb_present {
                let msb = current_poc & !(max_poc_lsb - 1);
                let cycles = e.delta_poc_msb_cycle_lt as i32;
                Some(msb.wrapping_sub(cycles.wrapping_mul(max_poc_lsb)) + lsb)
            } else {
                let mut pocs = self.pics.iter().map(|p| p.poc);
                pocs.find(|poc| poc & (max_poc_lsb - 1) == lsb)
            }
        };
        let (curr, foll): (Vec<_>, Vec<_>) = lt_entries.iter().partition(|e| e.used_by_curr);
        let lt_curr = curr.into_iter().map(lt_poc).collect();
        let lt_foll = foll.into_iter().filter_map(lt_poc).collect();

        RefPicSets {
            st_curr_before,
            st_curr_after,
            st_foll,
            lt_curr,
            lt_foll,
        }
    }

    fn build_ref_lists(
        &self,
        sets: &RefPicSets,
        slice_type: SliceType,
        num_ref_idx_active: &[u32; 2],
        ref_pic_list_mod: &[Vec<u32>; 2],
    ) -> [Vec<u32>; 2] {
        if matches!(slice_type, SliceType::I) {
            return [Vec::new(), Vec::new()];
        }

        // A picture that is missing keeps its place while the lists are built,
        // because the entries of a modification count it too.
        let find = |poc: i32| -> Option<u32> {
            let pic = self.pics.iter().find(|p| p.poc == poc)?;
            Some(pic.decode_index)
        };
        let before: Vec<_> = sets.st_curr_before.iter().map(|&p| find(p)).collect();
        let after: Vec<_> = sets.st_curr_after.iter().map(|&p| find(p)).collect();
        let lt: Vec<_> = sets.lt_curr.iter().map(|p| p.and_then(find)).collect();

        // (8-8) to (8-11): the pictures in order of priority, repeated until
        // the list is full; a modification picks its entries from there.
        let build = |x: usize, first: &[Option<u32>], second: &[Option<u32>]| -> Vec<u32> {
            let all = [first, second, &lt].concat();
            let pick = |i: usize| (!all.is_empty()).then(|| all[i % all.len()])?;
            let n = num_ref_idx_active[x] as usize;
            match &ref_pic_list_mod[x][..] {
                [] => (0..n).filter_map(pick).collect(),
                entries => entries.iter().filter_map(|&e| pick(e as usize)).collect(),
            }
        };
        let l0 = build(0, &before, &after);
        let l1 = if slice_type == SliceType::B {
            build(1, &after, &before)
        } else {
            Vec::new()
        };
        [l0, l1]
    }

    /// Remove DPB entries not in any reference set (8.3.2 "no longer needed").
    fn evict(&mut self, sets: &RefPicSets, max_dpb: u32) {
        let keep: Vec<i32> = sets
            .st_curr_before
            .iter()
            .chain(&sets.st_curr_after)
            .chain(&sets.st_foll)
            .chain(&sets.lt_foll)
            .chain(sets.lt_curr.iter().flatten())
            .copied()
            .collect();

        self.pics.retain(|p| keep.contains(&p.poc));

        // If still over limit, remove oldest short-term.
        while self.pics.len() as u32 >= max_dpb {
            if let Some(oldest) = self
                .pics
                .iter()
                .min_by_key(|p| p.decode_index)
                .map(|p| p.decode_index)
            {
                self.pics.retain(|p| p.decode_index != oldest);
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds a P picture that keeps `kept` (POC deltas, used by the current
    /// picture or not) and returns its L0.
    fn p_picture(
        dpb: &mut Dpb,
        poc: i32,
        kept: &[(i32, bool)],
        long_term: &[LtEntry],
        modification: &[u32],
    ) -> Vec<u32> {
        let rps = ShortTermRefPicSet {
            delta_poc_s0: kept.iter().map(|k| k.0).collect(),
            used_by_curr_s0: kept.iter().map(|k| k.1).collect(),
            ..Default::default()
        };
        let lists = [modification.to_vec(), Vec::new()];
        let References { lists: [l0, _], .. } = dpb.process(
            NalType::TrailR,
            poc,
            &rps,
            long_term,
            SliceType::P,
            &[1, 0],
            &lists,
            16,
            4,
        );
        l0
    }

    fn long_term(poc_lsb: u32, used_by_curr: bool) -> LtEntry {
        LtEntry {
            poc_lsb,
            used_by_curr,
            delta_poc_msb_present: false,
            delta_poc_msb_cycle_lt: 0,
        }
    }

    #[test]
    fn modification_picks_from_all_pictures() {
        let mut dpb = Dpb::default();
        p_picture(&mut dpb, 0, &[], &[], &[]);
        p_picture(&mut dpb, 1, &[(-1, true)], &[], &[]);
        p_picture(&mut dpb, 2, &[(-1, true), (-2, true)], &[], &[]);
        // One active entry: the third picture of the set, POC 0.
        let kept = [(-1, true), (-2, true), (-3, true)];
        assert_eq!(p_picture(&mut dpb, 3, &kept, &[], &[2]), [0]);
        // POC 2 is the third entry also if the second one (POC 9) is missing.
        let kept = [(-1, true), (5, true), (-2, true)];
        assert_eq!(p_picture(&mut dpb, 4, &kept, &[], &[2]), [2]);
    }

    #[test]
    fn long_term_pictures_match_exactly_and_stay() {
        let mut dpb = Dpb::default();
        p_picture(&mut dpb, 0, &[], &[], &[]);
        // Picture 1 keeps POC 0 but does not use it.
        assert_eq!(p_picture(&mut dpb, 1, &[], &[long_term(0, false)], &[]), []);
        assert_eq!(
            p_picture(&mut dpb, 2, &[(-1, false)], &[long_term(0, true)], &[]),
            [0]
        );
        // No picture has the LSB 7.
        assert_eq!(
            p_picture(&mut dpb, 3, &[(-1, false)], &[long_term(7, true)], &[]),
            []
        );
    }
}
