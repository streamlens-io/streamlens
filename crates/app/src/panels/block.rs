//! Block Info panel: everything about one block.

use iced::widget::{column, container, row, scrollable, text};
use iced::{Element, Fill};
use streamlens_types::{FrameAnalysis, Sao};

use super::pred_mode_color;
use crate::app::Message;
use crate::theme;

fn sao_text(sao: &Sao) -> String {
    let list = |offsets: &[i8; 4]| offsets.map(|o| format!("{o:+}")).join(" ");
    match sao {
        Sao::Off => "off".into(),
        Sao::Band { position, offsets } => format!("band {position}: {}", list(offsets)),
        Sao::Edge { class, offsets } => {
            let direction = ["0°", "90°", "135°", "45°"][*class as usize & 3];
            format!("edge {direction}: {}", list(offsets))
        }
    }
}

/// Block Info panel: everything about the block under the locked (or
/// hovered) pixel, with the coefficient table below the coding unit.
pub fn view<'a>(
    analysis: Option<&'a FrameAnalysis>,
    pixel: Option<(u16, u16)>,
    coefficients: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    let Some(a) = analysis else {
        return container(text("no frame decoded yet").size(12))
            .padding(10)
            .into();
    };
    let Some((x, y)) = pixel else {
        return container(text("hover a block in the video view, click to lock it").size(12))
            .padding(10)
            .into();
    };
    let Some(sb) = a.superblock_at(x, y) else {
        return container(text("outside coded area").size(12))
            .padding(10)
            .into();
    };

    let unit = if a.superblock_size == 16 { "MB" } else { "CTU" };
    let mut col = column![
        text(format!("{unit} @ ({}, {})", sb.rect.x, sb.rect.y))
            .size(12)
            .font(iced::Font::MONOSPACE),
        theme::kv(
            "Slice / tile",
            format!("{} / {}", sb.slice_index, sb.tile_index)
        ),
    ]
    .spacing(4);
    if let Some(edges) = a.edge_strengths_at(x, y) {
        col = col.push(theme::kv(
            "Deblock 4×4",
            format!("bS left {}, top {}", edges.left, edges.top),
        ));
    }
    if let Some(sao) = a.sao_at(x, y) {
        for (name, sao) in ["SAO Y", "SAO Cb", "SAO Cr"].into_iter().zip(sao) {
            col = col.push(theme::kv(name, sao_text(sao)));
        }
    }

    let Some(cu) = a.cus_of(sb).iter().find(|cu| cu.rect.contains(x, y)) else {
        return scrollable(col.padding(12)).into();
    };

    col = col.push(text("").size(4));
    col = col.push(
        row![
            theme::section("Coding unit"),
            theme::badge(format!("{:?}", cu.pred), pred_mode_color(cu.pred))
        ]
        .spacing(8)
        .align_y(iced::Alignment::Center),
    );
    col = col.push(theme::kv(
        "CU",
        format!(
            "{}×{} @ ({}, {}), depth {}",
            cu.rect.w, cu.rect.h, cu.rect.x, cu.rect.y, cu.depth
        ),
    ));
    col = col.push(theme::kv("QP", cu.qp.to_string()));
    if let Some(bits) = cu.bits {
        col = col.push(theme::kv(
            "Bits",
            if a.cu_bits_estimated {
                format!("~{} ({unit} share by area)", bits.total)
            } else {
                bits.total.to_string()
            },
        ));
    }

    col = col.push(coefficients);

    for (i, pu) in a.pus_of(cu).iter().enumerate() {
        col = col.push(text("").size(4));
        col = col.push(theme::kv(
            "PU",
            format!(
                "{i} · {}×{} @ ({}, {})",
                pu.rect.w, pu.rect.h, pu.rect.x, pu.rect.y
            ),
        ));
        if let Some(intra) = &pu.intra {
            col = col.push(theme::kv(
                "Intra",
                format!("luma {} / chroma {}", intra.luma_mode, intra.chroma_mode),
            ));
        }
        if let Some(inter) = &pu.inter {
            for list in 0..2 {
                if let Some(mv) = inter.mv[list] {
                    let refinfo = match (inter.ref_poc[list], inter.ref_idx[list]) {
                        (Some(poc), _) => format!(" → POC {poc}"),
                        (None, Some(idx)) => format!(" ref_idx {idx}"),
                        _ => String::new(),
                    };
                    col = col.push(theme::kv(
                        if list == 0 { "L0" } else { "L1" },
                        format!(
                            "({:+.2}, {:+.2}) px{refinfo}",
                            mv.x as f32 / 4.0,
                            mv.y as f32 / 4.0
                        ),
                    ));
                }
            }
            if let Some(merge) = inter.merge {
                col = col.push(theme::kv("Merge idx", merge.to_string()));
            }
        }
    }

    let tus = a.tus_of(cu);
    if !tus.is_empty() {
        let cbf = |v: Option<bool>| match v {
            Some(true) => "1",
            Some(false) => "0",
            None => "—", // decoder doesn't report chroma cbf
        };
        col = col.push(text("").size(4));
        col = col.push(theme::section(&format!("Transform units · {}", tus.len())));
        for tu in tus.iter().take(16) {
            col = col.push(
                text(format!(
                    "{}×{} @ ({}, {}) d{} cbf {}/{}/{}",
                    tu.rect.w,
                    tu.rect.h,
                    tu.rect.x,
                    tu.rect.y,
                    tu.depth,
                    tu.cbf_luma as u8,
                    cbf(tu.cbf_cb),
                    cbf(tu.cbf_cr)
                ))
                .size(11)
                .font(iced::Font::MONOSPACE)
                .color(theme::DIM),
            );
        }
    }

    scrollable(col.padding(12)).width(Fill).height(Fill).into()
}
