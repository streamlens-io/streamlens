//! Decoded picture buffer emulation (8.2.4 reference list construction,
//! 8.2.5 marking) at syntax level: tracks which decoded pictures are
//! reference-eligible and builds the default reference lists per slice.
//!
//! Pictures are stored as frames with a mark per field. The lists name
//! frames: they feed the BarChart reference arrows and
//! `FrameRecord::ref_frames`.

use crate::analyzer::HeldPicture;
use crate::h264::slice::{RefListMod, SliceType};
use crate::h264::{SliceHeader, Sps};

#[derive(Debug, Clone)]
struct Pic {
    /// `None` for a frame that only a gap in frame_num makes known
    /// ("non-existing", 8.2.5.2).
    decode_index: Option<u32>,
    frame_num: u32,
    poc: i32,
    long_term: bool,
    long_term_idx: u32,
    /// Which fields (top, bottom) are marked as used for reference.
    fields: [bool; 2],
}

impl Pic {
    fn is_frame(&self) -> bool {
        self.fields == [true; 2]
    }
}

/// A reference list entry: a frame, or with field decoding one field of it.
#[derive(Debug, Clone, Copy)]
struct Entry<'a> {
    pic: &'a Pic,
    /// The field has the parity of the current picture; always true for
    /// frames.
    same_parity: bool,
}

#[derive(Debug, Default)]
pub struct Dpb {
    pics: Vec<Pic>,
    /// PrevRefFrameNum (7.4.3); `None` before the first picture.
    prev_ref_frame_num: Option<u32>,
}

impl Dpb {
    /// 8.2.5.2: when frame_num is not the next one, the frames between take
    /// the place of older ones. Call for each new frame that is not an IDR,
    /// before anything else. Returns how many frames are missing.
    pub fn fill_gap(&mut self, sps: &Sps, sh: &SliceHeader) -> u32 {
        let max = 1u32 << sps.log2_max_frame_num;
        let prev = self.prev_ref_frame_num.unwrap_or(sh.frame_num) % max;
        if sh.frame_num == prev {
            return 0;
        }
        let missing = (sh.frame_num + max - prev - 1) % max;
        if missing > 0 {
            self.prev_ref_frame_num = Some((sh.frame_num + max - 1) % max);
        }
        // Older ones than these slide out again.
        let kept = missing.min(sps.max_num_ref_frames.max(1));
        for i in (1..=kept).rev() {
            let frame_num = (sh.frame_num + max - i) % max;
            self.slide(sps, frame_num);
            self.pics.push(Pic {
                decode_index: None,
                frame_num,
                poc: 0,
                long_term: false,
                long_term_idx: 0,
                fields: [true; 2],
            });
        }
        missing
    }

    /// The pictures marked as used for reference.
    pub fn held(&self) -> Box<[HeldPicture]> {
        let held = |p: &Pic| match p.decode_index {
            Some(decode_index) => HeldPicture::Decoded {
                decode_index,
                long_term: p.long_term,
            },
            None => HeldPicture::Missing {
                name: "frame_num",
                value: p.frame_num as i32,
            },
        };
        self.pics.iter().map(held).collect()
    }

    /// Builds reference lists L0/L1 for a slice, before its picture is added.
    /// Returns the decode-order indices of the frames in the first
    /// num_ref_idx_active entries; with field decoding each frame once.
    pub fn build_ref_lists(&self, sps: &Sps, sh: &SliceHeader, cur_poc: i32) -> [Vec<u32>; 2] {
        // Frame decoding uses only frames with both fields marked (8.2.4.2).
        let usable = |p: &&Pic| sh.field_pic_flag || p.is_frame();
        // A B slice does not count non-existing frames (8.2.4.2.3).
        let counts = |p: &&Pic| sh.slice_type != SliceType::B || p.decode_index.is_some();
        let short: Vec<&Pic> = self
            .pics
            .iter()
            .filter(|p| !p.long_term)
            .filter(usable)
            .filter(counts)
            .collect();
        let long: Vec<&Pic> = {
            let mut v: Vec<&Pic> = self
                .pics
                .iter()
                .filter(|p| p.long_term)
                .filter(usable)
                .collect();
            v.sort_by_key(|p| p.long_term_idx);
            v
        };

        let mut lists: [Vec<Entry>; 2] = [Vec::new(), Vec::new()];
        match sh.slice_type {
            SliceType::P | SliceType::Sp => {
                // 8.2.4.2.1, 8.2.4.2.2: short-term by FrameNumWrap descending.
                let mut s = short;
                s.sort_by_key(|p| std::cmp::Reverse(frame_num_wrap(p, sh.frame_num, sps)));
                lists[0] = entries(&s, &long, sh);
            }
            SliceType::B => {
                // 8.2.4.2.3, 8.2.4.2.4: L0 = past desc, future asc; L1 =
                // future asc, past desc.
                let (mut past, mut future): (Vec<&Pic>, Vec<&Pic>) =
                    short.into_iter().partition(|p| p.poc <= cur_poc);
                past.sort_by_key(|p| std::cmp::Reverse(p.poc));
                future.sort_by_key(|p| p.poc);

                let l0 = entries(&[past.as_slice(), &future].concat(), &long, sh);
                let mut l1 = entries(&[future, past].concat(), &long, sh);
                // If L1 == L0 and len > 1, swap its first two.
                if l1.len() > 1
                    && l0.iter().zip(&l1).all(|(a, b)| {
                        a.pic.decode_index == b.pic.decode_index && a.same_parity == b.same_parity
                    })
                {
                    l1.swap(0, 1);
                }
                lists = [l0, l1];
            }
            SliceType::I | SliceType::Si => {}
        }

        let mut out: [Vec<u32>; 2] = [Vec::new(), Vec::new()];
        for (i, mut list) in lists.into_iter().enumerate() {
            apply_modifications(&mut list, &sh.ref_list_mods[i], sh, sps);
            list.truncate(sh.num_ref_idx_active[i] as usize);
            for decode_index in list.iter().filter_map(|e| e.pic.decode_index) {
                if !sh.field_pic_flag || !out[i].contains(&decode_index) {
                    out[i].push(decode_index);
                }
            }
        }
        out
    }

    /// 8.2.5: marks the just-decoded picture and evicts per sliding window /
    /// MMCO. Call after `build_ref_lists`. Returns true if MMCO 5 occurred.
    pub fn mark_picture(
        &mut self,
        sps: &Sps,
        sh: &SliceHeader,
        decode_index: u32,
        poc: i32,
        is_ref: bool,
        is_idr: bool,
    ) -> bool {
        if is_ref {
            self.prev_ref_frame_num = Some(sh.frame_num);
        }
        let fields = if sh.field_pic_flag {
            [!sh.bottom_field_flag, sh.bottom_field_flag]
        } else {
            [true; 2]
        };
        if is_idr {
            self.pics.clear();
            if is_ref {
                let long_term = sh.idr_marking.map(|(_, lt)| lt).unwrap_or(false);
                self.pics.push(Pic {
                    decode_index: Some(decode_index),
                    frame_num: sh.frame_num,
                    poc,
                    long_term,
                    long_term_idx: 0,
                    fields,
                });
            }
            return false;
        }

        if !is_ref {
            return false;
        }
        let mut marking = Marking::default();
        if sh.adaptive_ref_pic_marking {
            marking = self.apply_mmcos(sh, sps, decode_index);
        } else {
            self.slide(sps, sh.frame_num);
        }
        let mmco5 = marking.mmco5;
        if mmco5 {
            self.prev_ref_frame_num = Some(0);
        }
        self.pics.push(Pic {
            decode_index: Some(decode_index),
            frame_num: if mmco5 { 0 } else { sh.frame_num },
            poc: if mmco5 { 0 } else { poc },
            long_term: marking.long_term_idx.is_some(),
            long_term_idx: marking.long_term_idx.unwrap_or(0),
            fields,
        });
        mmco5
    }

    /// Sliding window (8.2.5.3): evicts the oldest short-term picture when
    /// all places are taken.
    fn slide(&mut self, sps: &Sps, frame_num: u32) {
        if self.pics.len() < sps.max_num_ref_frames.max(1) as usize {
            return;
        }
        let short = self.pics.iter().enumerate().filter(|(_, p)| !p.long_term);
        let oldest = short.min_by_key(|(_, p)| frame_num_wrap(p, frame_num, sps));
        if let Some((oldest, _)) = oldest {
            self.pics.remove(oldest);
        }
    }

    /// 8.2.5 for the second field of the picture that was marked last. The
    /// sliding window does not apply to it (8.2.5.3).
    pub fn mark_second_field(&mut self, sps: &Sps, sh: &SliceHeader, decode_index: u32) {
        let marking = self.apply_mmcos(sh, sps, decode_index);
        let mut pics = self.pics.iter_mut();
        if let Some(p) = pics.find(|p| p.decode_index == Some(decode_index)) {
            p.fields[sh.bottom_field_flag as usize] = true;
            if let Some(idx) = marking.long_term_idx {
                (p.long_term, p.long_term_idx) = (true, idx);
            }
        }
    }

    /// Applies the operations of the picture `current` to the others.
    fn apply_mmcos(&mut self, sh: &SliceHeader, sps: &Sps, current: u32) -> Marking {
        let mut marking = Marking::default();
        // picNumX (8.2.5.4.1) as frame_num and the fields it names.
        let short_term = |difference_of_pic_nums_minus1: u32| {
            let pic_num = curr_pic_num(sh) - (difference_of_pic_nums_minus1 as i64 + 1);
            named_fields(pic_num.rem_euclid(max_pic_num(sh, sps)), sh)
        };
        for m in &sh.mmcos {
            match m.op {
                1 => {
                    let (frame_num, fields) = short_term(m.args[0]);
                    self.unmark(fields, |p| !p.long_term && p.frame_num as i64 == frame_num);
                }
                2 => {
                    let (idx, fields) = named_fields(m.args[0] as i64, sh);
                    self.unmark(fields, |p| p.long_term && p.long_term_idx as i64 == idx);
                }
                3 => {
                    let (frame_num, _) = short_term(m.args[0]);
                    let idx = m.args[1];
                    let is_named = |p: &Pic| p.frame_num as i64 == frame_num;
                    // Another picture loses the index; the second field of
                    // the same one gets it too (8.2.5.4.3).
                    self.pics
                        .retain(|p| !p.long_term || p.long_term_idx != idx || is_named(p));
                    let mut pics = self.pics.iter_mut();
                    if let Some(p) = pics.find(|p| !p.long_term && is_named(p)) {
                        (p.long_term, p.long_term_idx) = (true, idx);
                    }
                }
                4 => {
                    let max = m.args[0];
                    self.pics.retain(|p| !p.long_term || p.long_term_idx < max);
                }
                5 => {
                    self.pics.clear();
                    marking.mmco5 = true;
                }
                6 => {
                    let idx = m.args[1];
                    let is_current = |p: &Pic| p.decode_index == Some(current);
                    self.pics
                        .retain(|p| !p.long_term || p.long_term_idx != idx || is_current(p));
                    marking.long_term_idx = Some(idx);
                }
                _ => {}
            }
        }
        marking
    }

    /// Marks `fields` of the matching pictures as unused for reference.
    fn unmark(&mut self, fields: [bool; 2], matches: impl Fn(&Pic) -> bool) {
        for p in self.pics.iter_mut().filter(|p| matches(p)) {
            for (marked, unmark) in p.fields.iter_mut().zip(fields) {
                *marked &= !unmark;
            }
        }
        self.pics.retain(|p| p.fields != [false; 2]);
    }
}

/// What the MMCOs say about the picture that has them.
#[derive(Default)]
struct Marking {
    mmco5: bool,
    /// MMCO 6: it becomes a long-term picture.
    long_term_idx: Option<u32>,
}

/// FrameNumWrap (8-27) for a current picture with `frame_num`.
fn frame_num_wrap(p: &Pic, frame_num: u32, sps: &Sps) -> i64 {
    let max = 1i64 << sps.log2_max_frame_num;
    if p.frame_num > frame_num {
        p.frame_num as i64 - max
    } else {
        p.frame_num as i64
    }
}

/// CurrPicNum (7.4.3).
fn curr_pic_num(sh: &SliceHeader) -> i64 {
    match sh.field_pic_flag {
        true => 2 * sh.frame_num as i64 + 1,
        false => sh.frame_num as i64,
    }
}

/// MaxPicNum (7.4.3).
fn max_pic_num(sh: &SliceHeader, sps: &Sps) -> i64 {
    1i64 << (sps.log2_max_frame_num + sh.field_pic_flag as u8)
}

/// Splits a picture number into the number of its frame and the fields it
/// names: with field decoding, odd numbers are fields of the current parity
/// (8.2.4.1).
fn named_fields(pic_num: i64, sh: &SliceHeader) -> (i64, [bool; 2]) {
    if sh.field_pic_flag {
        let bottom = sh.bottom_field_flag == (pic_num % 2 == 1);
        (pic_num / 2, [!bottom, bottom])
    } else {
        (pic_num, [true; 2])
    }
}

/// An initial list: the short-term frames in their order, then the long-term
/// ones, or the fields of both.
fn entries<'a>(short: &[&'a Pic], long: &[&'a Pic], sh: &SliceHeader) -> Vec<Entry<'a>> {
    if sh.field_pic_flag {
        let mut list = alternate_fields(short, sh.bottom_field_flag);
        list.extend(alternate_fields(long, sh.bottom_field_flag));
        return list;
    }
    let same_parity = true;
    let frames = short.iter().chain(long);
    frames.map(|&pic| Entry { pic, same_parity }).collect()
}

/// 8.2.4.2.5: the fields of an ordered frame list, alternating between the
/// parities and starting with the current one. When one parity runs out, the
/// rest of the other follows.
fn alternate_fields<'a>(frames: &[&'a Pic], bottom: bool) -> Vec<Entry<'a>> {
    let of_parity = |same_parity: bool| {
        let field = (bottom == same_parity) as usize;
        frames
            .iter()
            .filter(move |p| p.fields[field])
            .map(move |&pic| Entry { pic, same_parity })
    };
    let (mut same, mut opposite) = (of_parity(true), of_parity(false));
    let mut out = Vec::with_capacity(2 * frames.len());
    loop {
        match (same.next(), opposite.next()) {
            (Some(s), Some(o)) => out.extend([s, o]),
            (Some(s), None) => {
                out.push(s);
                out.extend(same);
                return out;
            }
            (None, o) => {
                out.extend(o);
                out.extend(opposite);
                return out;
            }
        }
    }
}

/// 8.2.4.3: reorders `list` according to the modification operations.
fn apply_modifications(list: &mut Vec<Entry>, mods: &[RefListMod], sh: &SliceHeader, sps: &Sps) {
    let initial = list.clone();
    let max_pic_num = max_pic_num(sh, sps);
    let mut pred_pic_num = curr_pic_num(sh);
    let mut insert_at = 0usize;
    for m in mods {
        // The number of the frame, and whether a field has the parity of
        // the current picture.
        let split = |pic_num: i64| match sh.field_pic_flag {
            true => (pic_num / 2, pic_num % 2 == 1),
            false => (pic_num, true),
        };
        let target = match m.idc {
            0 | 1 => {
                let diff = m.value as i64 + 1;
                let step = if m.idc == 0 { -diff } else { diff };
                pred_pic_num = (pred_pic_num + step).rem_euclid(max_pic_num);
                let (frame_num, same_parity) = split(pred_pic_num);
                initial.iter().find(|e| {
                    !e.pic.long_term
                        && e.pic.frame_num as i64 == frame_num
                        && e.same_parity == same_parity
                })
            }
            2 => {
                let (idx, same_parity) = split(m.value as i64);
                initial.iter().find(|e| {
                    e.pic.long_term
                        && e.pic.long_term_idx as i64 == idx
                        && e.same_parity == same_parity
                })
            }
            _ => None,
        };
        if let Some(&e) = target {
            list.retain(|o| {
                o.pic.decode_index != e.pic.decode_index || o.same_parity != e.same_parity
            });
            list.insert(insert_at.min(list.len()), e);
            insert_at += 1;
        }
    }
}
