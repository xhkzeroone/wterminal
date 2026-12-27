//! Split panes: a binary tree of terminals, like Windows Terminal's panes.

use egui::{Rect, pos2};
use serde::{Deserialize, Serialize};

/// Gap between two panes (the divider), in points.
pub const GAP: f32 = 2.0;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Node {
    /// A pane: id of its terminal session.
    Leaf(u64),
    /// `side_by_side`: a | b (vertical divider); otherwise a above b.
    Split {
        side_by_side: bool,
        ratio: f32,
        a: Box<Node>,
        b: Box<Node>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

/// A divider of a split, for dragging: path to the split node, its rect, and the parent rect.
pub struct Divider {
    pub path: Vec<bool>,
    pub rect: Rect,
    pub area: Rect,
    pub side_by_side: bool,
}

impl Node {
    pub fn leaves(&self) -> Vec<u64> {
        let mut v = vec![];
        self.collect(&mut v);
        v
    }

    fn collect(&self, v: &mut Vec<u64>) {
        match self {
            Node::Leaf(id) => v.push(*id),
            Node::Split { a, b, .. } => {
                a.collect(v);
                b.collect(v);
            }
        }
    }

    pub fn contains(&self, id: u64) -> bool {
        match self {
            Node::Leaf(x) => *x == id,
            Node::Split { a, b, .. } => a.contains(id) || b.contains(id),
        }
    }

    /// Split the pane `id`: the new pane `new` goes right of it (or below).
    pub fn split(&mut self, id: u64, new: u64, side_by_side: bool) -> bool {
        match self {
            Node::Leaf(x) if *x == id => {
                *self = Node::Split {
                    side_by_side,
                    ratio: 0.5,
                    a: Box::new(Node::Leaf(id)),
                    b: Box::new(Node::Leaf(new)),
                };
                true
            }
            Node::Leaf(_) => false,
            Node::Split { a, b, .. } => {
                a.split(id, new, side_by_side) || b.split(id, new, side_by_side)
            }
        }
    }

    /// Remove pane `id`; its sibling takes the place of the split. False if `id` is the root.
    pub fn remove(&mut self, id: u64) -> bool {
        let Node::Split { a, b, .. } = self else {
            return false;
        };
        if **a == Node::Leaf(id) {
            *self = (**b).clone();
            return true;
        }
        if **b == Node::Leaf(id) {
            *self = (**a).clone();
            return true;
        }
        a.remove(id) || b.remove(id)
    }

    /// Rects of all panes inside `area`.
    pub fn rects(&self, area: Rect, out: &mut Vec<(u64, Rect)>) {
        match self {
            Node::Leaf(id) => out.push((*id, area)),
            Node::Split {
                side_by_side,
                ratio,
                a,
                b,
            } => {
                let (ra, rb) = halves(area, *side_by_side, *ratio);
                a.rects(ra, out);
                b.rects(rb, out);
            }
        }
    }

    pub fn dividers(&self, area: Rect, path: &mut Vec<bool>, out: &mut Vec<Divider>) {
        if let Node::Split {
            side_by_side,
            ratio,
            a,
            b,
        } = self
        {
            let (ra, rb) = halves(area, *side_by_side, *ratio);
            let rect = if *side_by_side {
                Rect::from_min_max(pos2(ra.max.x, area.min.y), pos2(rb.min.x, area.max.y))
            } else {
                Rect::from_min_max(pos2(area.min.x, ra.max.y), pos2(area.max.x, rb.min.y))
            };
            out.push(Divider {
                path: path.clone(),
                rect,
                area,
                side_by_side: *side_by_side,
            });
            path.push(false);
            a.dividers(ra, path, out);
            path.pop();
            path.push(true);
            b.dividers(rb, path, out);
            path.pop();
        }
    }

    pub fn at_path(&mut self, path: &[bool]) -> Option<&mut Node> {
        let mut n = self;
        for &right in path {
            match n {
                Node::Split { a, b, .. } => n = if right { b } else { a },
                Node::Leaf(_) => return None,
            }
        }
        Some(n)
    }

    pub fn set_ratio(&mut self, path: &[bool], r: f32) {
        if let Some(Node::Split { ratio, .. }) = self.at_path(path) {
            *ratio = r.clamp(0.1, 0.9);
        }
    }

    /// Grow/shrink the split that holds `id` along `dir` (Alt+Shift+arrows).
    pub fn resize_toward(&mut self, id: u64, dir: Dir, step: f32) -> bool {
        match self {
            Node::Leaf(_) => false,
            Node::Split {
                side_by_side,
                ratio,
                a,
                b,
            } => {
                let in_a = a.contains(id);
                let in_b = b.contains(id);
                if !in_a && !in_b {
                    return false;
                }
                let inner = if in_a {
                    a.resize_toward(id, dir, step)
                } else {
                    b.resize_toward(id, dir, step)
                };
                if inner {
                    return true;
                }
                let matches = matches!(
                    (dir, *side_by_side),
                    (Dir::Left | Dir::Right, true) | (Dir::Up | Dir::Down, false)
                );
                if !matches {
                    return false;
                }
                let d = if matches!(dir, Dir::Right | Dir::Down) {
                    step
                } else {
                    -step
                };
                *ratio = (*ratio + d).clamp(0.1, 0.9);
                true
            }
        }
    }

    /// Numbers leaves by their order (for the hand-over), with `map` giving the session ids.
    pub fn renumber(&self, map: &dyn Fn(u64) -> u64) -> Node {
        match self {
            Node::Leaf(id) => Node::Leaf(map(*id)),
            Node::Split {
                side_by_side,
                ratio,
                a,
                b,
            } => Node::Split {
                side_by_side: *side_by_side,
                ratio: *ratio,
                a: Box::new(a.renumber(map)),
                b: Box::new(b.renumber(map)),
            },
        }
    }
}

fn halves(area: Rect, side_by_side: bool, ratio: f32) -> (Rect, Rect) {
    if side_by_side {
        let x = (area.min.x + area.width() * ratio).round();
        (
            Rect::from_min_max(area.min, pos2(x - GAP / 2.0, area.max.y)),
            Rect::from_min_max(pos2(x + GAP / 2.0, area.min.y), area.max),
        )
    } else {
        let y = (area.min.y + area.height() * ratio).round();
        (
            Rect::from_min_max(area.min, pos2(area.max.x, y - GAP / 2.0)),
            Rect::from_min_max(pos2(area.min.x, y + GAP / 2.0), area.max),
        )
    }
}

/// The pane next to `from` in direction `dir` (Alt+arrows), by geometry.
pub fn neighbor(rects: &[(u64, Rect)], from: u64, dir: Dir) -> Option<u64> {
    let r = rects.iter().find(|(id, _)| *id == from)?.1;
    let c = r.center();
    rects
        .iter()
        .filter(|(id, o)| {
            *id != from
                && match dir {
                    Dir::Left => o.max.x <= r.min.x + 1.0 && o.min.y < r.max.y && o.max.y > r.min.y,
                    Dir::Right => {
                        o.min.x >= r.max.x - 1.0 && o.min.y < r.max.y && o.max.y > r.min.y
                    }
                    Dir::Up => o.max.y <= r.min.y + 1.0 && o.min.x < r.max.x && o.max.x > r.min.x,
                    Dir::Down => o.min.y >= r.max.y - 1.0 && o.min.x < r.max.x && o.max.x > r.min.x,
                }
        })
        .min_by(|(_, a), (_, b)| a.center().distance(c).total_cmp(&b.center().distance(c)))
        .map(|(id, _)| *id)
}
