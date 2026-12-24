//! profile_tier_level() syntax (7.3.3).

use crate::bitread::{BitReader, FieldSink};
use crate::Error;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileTierLevel {
    pub general_profile_space: u8,
    pub general_tier_flag: bool,
    pub general_profile_idc: u8,
    pub general_level_idc: u8,
}

impl ProfileTierLevel {
    /// Profile name from general_profile_idc (Annex A).
    pub fn profile_name(&self) -> &'static str {
        match self.general_profile_idc {
            1 => "Main",
            2 => "Main 10",
            3 => "Main Still Picture",
            4 => "Range Extensions",
            5 => "High Throughput",
            9 => "Screen Content Coding",
            11 => "High Throughput Screen Content Coding",
            _ => "Unknown",
        }
    }

    /// Level formatted as "major.minor" (general_level_idc / 30).
    pub fn level_name(&self) -> String {
        let idc = self.general_level_idc as u32;
        format!("{}.{}", idc / 30, (idc % 30) / 3)
    }

    /// "Main" or "High" tier (A.4.1).
    pub fn tier_name(&self) -> &'static str {
        if self.general_tier_flag {
            "High"
        } else {
            "Main"
        }
    }
}

/// The compatibility and constraint flags after `*_profile_idc` (7.3.3):
/// 80 bits whose layout depends on the profile. `prefix` is `general` or
/// `sub_layer`.
fn parse_profile_flags<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    prefix: &str,
    profile_idc: u8,
) -> Result<(), Error> {
    let mut compat = [false; 32];
    for (j, c) in compat.iter_mut().enumerate() {
        *c = r.flag(&format!("{prefix}_profile_compatibility_flag[{j}]"))?;
    }
    for f in [
        "progressive_source_flag",
        "interlaced_source_flag",
        "non_packed_constraint_flag",
        "frame_only_constraint_flag",
    ] {
        r.flag(&format!("{prefix}_{f}"))?;
    }
    let is = |p: u8| profile_idc == p || compat[p as usize];
    if (4..=11).any(is) {
        for f in [
            "max_12bit_constraint_flag",
            "max_10bit_constraint_flag",
            "max_8bit_constraint_flag",
            "max_422chroma_constraint_flag",
            "max_420chroma_constraint_flag",
            "max_monochrome_constraint_flag",
            "intra_constraint_flag",
            "one_picture_only_constraint_flag",
            "lower_bit_rate_constraint_flag",
        ] {
            r.flag(&format!("{prefix}_{f}"))?;
        }
        if [5, 9, 10, 11].into_iter().any(is) {
            r.flag(&format!("{prefix}_max_14bit_constraint_flag"))?;
            r.u(33, &format!("{prefix}_reserved_zero_33bits"))?;
        } else {
            r.u(34, &format!("{prefix}_reserved_zero_34bits"))?;
        }
    } else if is(2) {
        r.u(7, &format!("{prefix}_reserved_zero_7bits"))?;
        r.flag(&format!("{prefix}_one_picture_only_constraint_flag"))?;
        r.u(35, &format!("{prefix}_reserved_zero_35bits"))?;
    } else {
        r.u(43, &format!("{prefix}_reserved_zero_43bits"))?;
    }
    if [1, 2, 3, 4, 5, 9, 11].into_iter().any(is) {
        r.flag(&format!("{prefix}_inbld_flag"))?;
    } else {
        r.flag(&format!("{prefix}_reserved_zero_bit"))?;
    }
    Ok(())
}

/// profile_tier_level(profilePresentFlag, maxNumSubLayersMinus1) — 7.3.3.
pub fn parse_ptl<S: FieldSink>(
    r: &mut BitReader<'_, S>,
    profile_present_flag: bool,
    max_num_sub_layers_minus1: u8,
) -> Result<ProfileTierLevel, Error> {
    r.group("profile_tier_level", |r| {
        let mut ptl = ProfileTierLevel::default();
        if profile_present_flag {
            ptl.general_profile_space = r.u(2, "general_profile_space")? as u8;
            ptl.general_tier_flag = r.flag("general_tier_flag")?;
            ptl.general_profile_idc = r.u(5, "general_profile_idc")? as u8;
            parse_profile_flags(r, "general", ptl.general_profile_idc)?;
        }
        ptl.general_level_idc = r.u(8, "general_level_idc")? as u8;

        // sub_layer_profile_present_flag[i] and sub_layer_level_present_flag[i]
        let mut sub_layer_profile_present = [false; 8];
        let mut sub_layer_level_present = [false; 8];
        for i in 0..max_num_sub_layers_minus1 as usize {
            sub_layer_profile_present[i] = r.flag("sub_layer_profile_present_flag")?;
            sub_layer_level_present[i] = r.flag("sub_layer_level_present_flag")?;
        }
        // reserved_zero_2bits: only present when maxNumSubLayersMinus1 > 0 (7.3.3).
        if max_num_sub_layers_minus1 > 0 {
            for _ in max_num_sub_layers_minus1..8 {
                r.u(2, "reserved_zero_2bits")?;
            }
        }
        // sub-layer profile/level data
        for i in 0..max_num_sub_layers_minus1 as usize {
            if sub_layer_profile_present[i] {
                r.u(2, "sub_layer_profile_space")?;
                r.flag("sub_layer_tier_flag")?;
                let idc = r.u(5, "sub_layer_profile_idc")? as u8;
                parse_profile_flags(r, "sub_layer", idc)?;
            }
            if sub_layer_level_present[i] {
                r.u(8, "sub_layer_level_idc")?;
            }
        }
        Ok(ptl)
    })
}
