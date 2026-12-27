//! Box drawing (U+2500–U+257F), block elements (U+2580–U+259F) and the powerline triangles
//! drawn as shapes that fill the cell exactly, so frames of TUI programs join up whatever the
//! font has.

use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, pos2};

/// Weights of the four arms (left, right, up, down): 0 none, 1 light, 2 heavy, 3 double.
/// 'd' = dashed variants, handled separately.
const LINES: [&str; 0x4C] = [
    "1100", "2200", "0011", "0022", "d", "d", "d", "d", "d", "d", "d", "d", // 2500–250B
    "0101", "0201", "0102", "0202", "1001", "2001", "1002", "2002", // 250C–2513
    "0110", "0210", "0120", "0220", "1010", "2010", "1020", "2020", // 2514–251B
    "0111", "0211", "0121", "0112", "0122", "0221", "0212", "0222", // 251C–2523
    "1011", "2011", "1021", "1012", "1022", "2021", "2012", "2022", // 2524–252B
    "1101", "2101", "1201", "2201", "1102", "2102", "1202", "2202", // 252C–2533
    "1110", "2110", "1210", "2210", "1120", "2120", "1220", "2220", // 2534–253B
    "1111", "2111", "1211", "2211", "1121", "1112", "1122", "2121", // 253C–2543
    "1221", "2112", "1212", "2221", "2212", "2122", "1222", "2222", // 2544–254B
];

const DOUBLE: [&str; 0x1D] = [
    "3300", "0033", "0301", "0103", "0303", "3001", "1003", "3003", // 2550–2557
    "0310", "0130", "0330", "3010", "1030", "3030", "0311", "0133", // 2558–255F
    "0333", "3011", "1033", "3033", "3301", "1103", "3303", "3310", // 2560–2567
    "1130", "3330", "3311", "1133", "3333", // 2568–256C
];

fn arms(s: &str) -> [u8; 4] {
    let b = s.as_bytes();
    [b[0] - b'0', b[1] - b'0', b[2] - b'0', b[3] - b'0']
}

/// Snap to physical pixels.
fn snap(v: f32, ppp: f32) -> f32 {
    (v * ppp).round() / ppp
}

/// Draw `c` into the cell `r`; false if it is not one of ours.
pub fn draw(p: &Painter, r: Rect, c: char, col: Color32, ppp: f32) -> bool {
    let u = c as u32;
    let light = (snap((r.width() / 9.0).max(1.0 / ppp), ppp)).max(1.0 / ppp);
    let heavy = light * 2.0;
    let cx = snap(r.center().x, ppp);
    let cy = snap(r.center().y, ppp);
    match u {
        0x2500..=0x254B => {
            let s = LINES[(u - 0x2500) as usize];
            if s == "d" {
                let k = u - 0x2504;
                let horizontal = k % 4 < 2;
                let w = if k % 2 == 0 { light } else { heavy };
                let n = if k < 4 { 3 } else { 4 };
                dashes(p, r, horizontal, n, w, col, cx, cy);
            } else {
                lines(p, r, arms(s), light, heavy, col, cx, cy);
            }
            true
        }
        0x254C..=0x254F => {
            let k = u - 0x254C;
            dashes(
                p,
                r,
                k < 2,
                2,
                if k % 2 == 0 { light } else { heavy },
                col,
                cx,
                cy,
            );
            true
        }
        0x2550..=0x256C => {
            lines(
                p,
                r,
                arms(DOUBLE[(u - 0x2550) as usize]),
                light,
                heavy,
                col,
                cx,
                cy,
            );
            true
        }
        0x256D..=0x2570 => {
            arc(p, r, u - 0x256D, light, col, cx, cy);
            true
        }
        0x2571..=0x2573 => {
            let s = Stroke::new(light, col);
            if u != 0x2572 {
                p.line_segment([r.left_bottom(), r.right_top()], s);
            }
            if u != 0x2571 {
                p.line_segment([r.left_top(), r.right_bottom()], s);
            }
            true
        }
        0x2574..=0x257F => {
            let a: [u8; 4] = match u {
                0x2574 => [1, 0, 0, 0],
                0x2575 => [0, 0, 1, 0],
                0x2576 => [0, 1, 0, 0],
                0x2577 => [0, 0, 0, 1],
                0x2578 => [2, 0, 0, 0],
                0x2579 => [0, 0, 2, 0],
                0x257A => [0, 2, 0, 0],
                0x257B => [0, 0, 0, 2],
                0x257C => [1, 2, 0, 0],
                0x257D => [0, 0, 1, 2],
                0x257E => [2, 1, 0, 0],
                _ => [0, 0, 2, 1],
            };
            lines(p, r, a, light, heavy, col, cx, cy);
            true
        }
        0x2580..=0x259F => {
            blocks(p, r, u, col);
            true
        }
        // powerline: solid and thin triangles
        0xE0B0 | 0xE0B2 => {
            let pts = if u == 0xE0B0 {
                vec![r.left_top(), pos2(r.max.x, r.center().y), r.left_bottom()]
            } else {
                vec![r.right_top(), r.right_bottom(), pos2(r.min.x, r.center().y)]
            };
            p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
            true
        }
        0xE0B1 | 0xE0B3 => {
            let pts = if u == 0xE0B1 {
                vec![r.left_top(), pos2(r.max.x, r.center().y), r.left_bottom()]
            } else {
                vec![r.right_top(), pos2(r.min.x, r.center().y), r.right_bottom()]
            };
            p.add(Shape::line(pts, Stroke::new(light, col)));
            true
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn lines(p: &Painter, r: Rect, a: [u8; 4], light: f32, heavy: f32, col: Color32, cx: f32, cy: f32) {
    let width = |w: u8| if w == 2 { heavy } else { light };
    let gap = light * 1.5; // distance of each line of a double line from the middle
    // any double arm crossing: the other arms stop at the outer double line
    let has_double_v = a[2] == 3 || a[3] == 3;
    let has_double_h = a[0] == 3 || a[1] == 3;
    let max_h = a[0].max(a[1]).min(2);
    let max_v = a[2].max(a[3]).min(2);
    // horizontal arms
    for (i, w) in [a[0], a[1]].into_iter().enumerate() {
        if w == 0 {
            continue;
        }
        let left = i == 0;
        let ext = if has_double_v {
            gap + light / 2.0
        } else {
            width(max_v) / 2.0
        };
        let (x0, x1) = if left {
            (r.min.x, cx + ext)
        } else {
            (cx - ext, r.max.x)
        };
        if w == 3 {
            for dy in [-gap, gap] {
                p.rect_filled(
                    Rect::from_min_max(
                        pos2(x0, cy + dy - light / 2.0),
                        pos2(x1, cy + dy + light / 2.0),
                    ),
                    0.0,
                    col,
                );
            }
        } else {
            let t = width(w);
            p.rect_filled(
                Rect::from_min_max(pos2(x0, cy - t / 2.0), pos2(x1, cy + t / 2.0)),
                0.0,
                col,
            );
        }
    }
    // vertical arms
    for (i, w) in [a[2], a[3]].into_iter().enumerate() {
        if w == 0 {
            continue;
        }
        let up = i == 0;
        let ext = if has_double_h {
            gap + light / 2.0
        } else {
            width(max_h) / 2.0
        };
        let (y0, y1) = if up {
            (r.min.y, cy + ext)
        } else {
            (cy - ext, r.max.y)
        };
        if w == 3 {
            for dx in [-gap, gap] {
                p.rect_filled(
                    Rect::from_min_max(
                        pos2(cx + dx - light / 2.0, y0),
                        pos2(cx + dx + light / 2.0, y1),
                    ),
                    0.0,
                    col,
                );
            }
        } else {
            let t = width(w);
            p.rect_filled(
                Rect::from_min_max(pos2(cx - t / 2.0, y0), pos2(cx + t / 2.0, y1)),
                0.0,
                col,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn dashes(
    p: &Painter,
    r: Rect,
    horizontal: bool,
    n: usize,
    w: f32,
    col: Color32,
    cx: f32,
    cy: f32,
) {
    let len = if horizontal { r.width() } else { r.height() };
    let seg = len / n as f32;
    for i in 0..n {
        let a = i as f32 * seg + seg * 0.15;
        let b = (i + 1) as f32 * seg - seg * 0.15;
        let rr = if horizontal {
            Rect::from_min_max(
                pos2(r.min.x + a, cy - w / 2.0),
                pos2(r.min.x + b, cy + w / 2.0),
            )
        } else {
            Rect::from_min_max(
                pos2(cx - w / 2.0, r.min.y + a),
                pos2(cx + w / 2.0, r.min.y + b),
            )
        };
        p.rect_filled(rr, 0.0, col);
    }
}

/// ╭ ╮ ╯ ╰ : k = 0..3
#[allow(clippy::too_many_arguments)]
fn arc(p: &Painter, r: Rect, k: u32, w: f32, col: Color32, cx: f32, cy: f32) {
    let rad = (r.width().min(r.height()) / 2.0).max(1.0);
    // (horizontal side +1 right / -1 left, vertical side +1 down / -1 up)
    let (sx, sy) = match k {
        0 => (1.0, 1.0),
        1 => (-1.0, 1.0),
        2 => (-1.0, -1.0),
        _ => (1.0, -1.0),
    };
    let center = pos2(cx + sx * rad, cy + sy * rad);
    let mut pts: Vec<Pos2> = vec![];
    // straight part from the edge toward the arc
    let edge_y = if sy > 0.0 { r.max.y } else { r.min.y };
    let edge_x = if sx > 0.0 { r.max.x } else { r.min.x };
    pts.push(pos2(cx, edge_y));
    let n = 12;
    for i in 0..=n {
        let t = i as f32 / n as f32 * std::f32::consts::FRAC_PI_2;
        // from (cx, center.y) to (center.x, cy)
        pts.push(pos2(
            center.x - sx * rad * t.cos(),
            center.y - sy * rad * t.sin(),
        ));
    }
    pts.push(pos2(edge_x, cy));
    p.add(Shape::line(pts, Stroke::new(w, col)));
}

fn blocks(p: &Painter, r: Rect, u: u32, col: Color32) {
    let (w, h) = (r.width(), r.height());
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| {
        Rect::from_min_max(
            pos2(r.min.x + x0 * w, r.min.y + y0 * h),
            pos2(r.min.x + x1 * w, r.min.y + y1 * h),
        )
    };
    let fill = |rr: Rect| {
        p.rect_filled(rr, 0.0, col);
    };
    match u {
        0x2580 => fill(rect(0.0, 0.0, 1.0, 0.5)),
        0x2581..=0x2587 => {
            let k = (u - 0x2580) as f32 / 8.0;
            fill(rect(0.0, 1.0 - k, 1.0, 1.0));
        }
        0x2588 => fill(r),
        0x2589..=0x258F => {
            let k = (0x2590 - u) as f32 / 8.0;
            fill(rect(0.0, 0.0, k, 1.0));
        }
        0x2590 => fill(rect(0.5, 0.0, 1.0, 1.0)),
        0x2591..=0x2593 => {
            let a = [64u8, 128, 192][(u - 0x2591) as usize];
            p.rect_filled(
                r,
                0.0,
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), a),
            );
        }
        0x2594 => fill(rect(0.0, 0.0, 1.0, 0.125)),
        0x2595 => fill(rect(0.875, 0.0, 1.0, 1.0)),
        _ => {
            // quadrants ▖▗▘▙▚▛▜▝▞▟: bits UL UR LL LR
            let q: u8 = match u {
                0x2596 => 0b0010,
                0x2597 => 0b0001,
                0x2598 => 0b1000,
                0x2599 => 0b1011,
                0x259A => 0b1001,
                0x259B => 0b1110,
                0x259C => 0b1101,
                0x259D => 0b0100,
                0x259E => 0b0110,
                _ => 0b0111,
            };
            for (bit, (x, y)) in [
                (0b1000, (0.0, 0.0)),
                (0b0100, (0.5, 0.0)),
                (0b0010, (0.0, 0.5)),
                (0b0001, (0.5, 0.5)),
            ] {
                if q & bit != 0 {
                    fill(rect(x, y, x + 0.5, y + 0.5));
                }
            }
        }
    }
}
