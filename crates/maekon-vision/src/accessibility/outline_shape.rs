//! The picture of the outline around one cell (#14442).
//!
//! Apart from any platform call, so that the mutation gates measure it on Linux.

use maekon_core::models::gui::price_cell::Area;

// A cell can have any background. One of these two stands out against each of them.
const DARK: u32 = 0xff1c_1917;
const LIGHT: u32 = 0xffff_ffff;
const CLEAR: u32 = 0;

/// No cell is larger than this. It limits the memory of the picture.
const MAX_SIDE: i32 = 2_048;
/// Two logical pixels at ten times the usual scale. No display has a larger one.
const MAX_BAND: i32 = 20;

/// A frame whose hole is the cell.
#[derive(Clone, PartialEq, Eq)]
pub struct Picture {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    /// Premultiplied ARGB, row by row from the top.
    pub pixels: Vec<u32>,
}

/// `None` when `area` is not the area of a cell, or the scale is not known.
pub fn picture(area: Area, dpi: u32) -> Option<Picture> {
    let side = |from: i32, to: i32| {
        let side = to.checked_sub(from)?;
        (1..=MAX_SIDE).contains(&side).then_some(side)
    };
    // Each band is two logical pixels wide, the least that is easy to notice.
    let band = i32::try_from(dpi)
        .ok()?
        .saturating_mul(2)
        .saturating_add(48)
        / 96;
    if !(1..=MAX_BAND).contains(&band) {
        return None;
    }
    let rim = 2 * band;
    let width = side(area.left, area.right)? + 2 * rim;
    let height = side(area.top, area.bottom)? + 2 * rim;
    let pixel = |x: i32, y: i32| {
        let edge = x.min(y).min(width - 1 - x).min(height - 1 - y);
        if edge < band {
            LIGHT
        } else if edge < rim {
            DARK
        } else {
            CLEAR
        }
    };
    let row = |y| (0..width).map(move |x| pixel(x, y));
    Some(Picture {
        left: area.left.checked_sub(rim)?,
        top: area.top.checked_sub(rim)?,
        width,
        height,
        pixels: (0..height).flat_map(row).collect(),
    })
}

#[cfg(test)]
#[path = "outline_shape/tests.rs"]
mod tests;
