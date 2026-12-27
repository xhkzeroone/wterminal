//! Drawing a terminal pane with egui, and turning keyboard / mouse input into bytes for the
//! shell (or into selection, scrolling and links).

use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{Match, RegexIter, RegexSearch};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{CursorShape, NamedColor};
use egui::{
    Color32, CursorIcon, Event, Key, Modifiers, PointerButton, Rect, Sense, Stroke, Ui, pos2, vec2,
};

use crate::colors::{self, Scheme};
use crate::fonts::{self, Faces};
use crate::session::{Proxy, Session, Size};

/// Space between the pane edge and the text (Windows Terminal uses 8).
pub const PADDING: f32 = 8.0;
pub const SCROLLBAR_W: f32 = 10.0;

#[derive(Clone, Copy, Debug)]
pub struct Metrics {
    pub size: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    /// Galley height of the font (text is centered vertically in the cell).
    pub row_h: f32,
    pub faces: Faces,
    pub ready: bool,
}

impl Metrics {
    pub fn new(ctx: &egui::Context, size: f32, faces: Faces) -> Metrics {
        let ready = fonts::ready(ctx);
        let (font, _) = fonts::font(size, false, false, faces, ready);
        let ppp = ctx.pixels_per_point();
        let (w, h) = ctx.fonts_mut(|f| (f.glyph_width(&font, 'M'), f.row_height(&font)));
        Metrics {
            size,
            cell_w: w.max(1.0),
            cell_h: ((h * ppp).ceil() / ppp).max(1.0),
            row_h: h,
            faces,
            ready,
        }
    }

    /// Terminal size that fits in a pane rect.
    pub fn grid_size(&self, rect: Rect) -> Size {
        let w = rect.width() - 2.0 * PADDING - SCROLLBAR_W;
        let h = rect.height() - 2.0 * PADDING;
        Size {
            cols: ((w / self.cell_w).floor() as usize).max(2),
            rows: ((h / self.cell_h).floor() as usize).max(1),
        }
    }
}

/// Per-pane UI state.
#[derive(Default)]
pub struct PaneView {
    pub preedit: String,
    clicks: u32,
    last_click: Option<(Instant, egui::Pos2)>,
    selecting: bool,
    scroll_acc: f32,
    /// Mouse cell last reported to a program that tracks motion.
    last_report: Option<(usize, usize)>,
    report_button: Option<u8>,
    scrollbar_drag: Option<(f32, usize)>,
    pub blink_epoch: Option<Instant>,
    scrollbar_shown: Option<Instant>,
    /// Rect of the text area last frame (for the IME cursor).
    pub cursor_rect: Option<Rect>,
}

/// Search in the focused pane (Ctrl+Shift+F).
#[derive(Default)]
pub struct Search {
    pub query: String,
    pub case: bool,
    pub regex: Option<RegexSearch>,
    pub built_for: (String, bool),
    pub current: Option<Match>,
    pub focus_box: bool,
    pub not_found: bool,
}

impl Search {
    pub fn rebuild(&mut self) {
        let key = (self.query.clone(), self.case);
        if key == self.built_for {
            return;
        }
        self.built_for = key;
        self.current = None;
        self.not_found = false;
        self.regex = if self.query.is_empty() {
            None
        } else {
            let pat = format!(
                "{}{}",
                if self.case { "(?-i)" } else { "(?i)" },
                regex::escape(&self.query)
            );
            RegexSearch::new(&pat).ok()
        };
    }

    /// Jump to the next match (upwards, like Windows Terminal, when `up`).
    pub fn step(&mut self, term: &mut Term<Proxy>, up: bool) {
        self.rebuild();
        let Some(re) = self.regex.as_mut() else {
            return;
        };
        let dir = if up {
            Direction::Left
        } else {
            Direction::Right
        };
        let origin = match &self.current {
            Some(m) if up => *m.start(),
            Some(m) => *m.end(),
            None => {
                let g = term.grid();
                if up {
                    Point::new(
                        Line(g.screen_lines() as i32 - 1 - g.display_offset() as i32),
                        g.last_column(),
                    )
                } else {
                    Point::new(Line(-(g.display_offset() as i32)), Column(0))
                }
            }
        };
        let side = if up { Side::Left } else { Side::Right };
        // step off the current match so the same one is not found again
        let origin = if self.current.is_some() {
            if up {
                origin.sub(term, alacritty_terminal::index::Boundary::None, 1)
            } else {
                origin.add(term, alacritty_terminal::index::Boundary::None, 1)
            }
        } else {
            origin
        };
        match term.search_next(re, origin, dir, side, None) {
            Some(m) => {
                term.scroll_to_point(*m.start());
                term.scroll_to_point(*m.end());
                self.current = Some(m);
                self.not_found = false;
            }
            None => {
                self.current = None;
                self.not_found = true;
            }
        }
    }
}

/// What the app should do after a pane was drawn.
#[derive(Default)]
pub struct PaneOut {
    pub clicked: bool,
    pub menu: Option<MenuAction>,
    pub zoom: i32,
    pub copy: Option<String>,
    pub open_link: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuAction {
    Copy,
    Paste,
    SelectAll,
    Find,
    SplitRight,
    SplitDown,
    Clear,
    ClosePane,
    OpenLink(String),
    CopyLink(String),
}

fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

fn point_at(
    m: &Metrics,
    origin: egui::Pos2,
    size: Size,
    offset: usize,
    p: egui::Pos2,
) -> (Point, Side, usize, usize) {
    let fx = (p.x - origin.x) / m.cell_w;
    let fy = (p.y - origin.y) / m.cell_h;
    let col = (fx.max(0.0) as usize).min(size.cols - 1);
    let row = (fy.max(0.0) as usize).min(size.rows - 1);
    let side = if fx - fx.floor() < 0.5 || fx < 0.0 {
        Side::Left
    } else {
        Side::Right
    };
    let side = if fx >= size.cols as f32 {
        Side::Right
    } else {
        side
    };
    (
        Point::new(Line(row as i32 - offset as i32), Column(col)),
        side,
        col,
        row,
    )
}

/// Text of one screen line (for link detection), with the column of each char.
fn line_text(term: &Term<Proxy>, line: Line) -> (String, Vec<usize>) {
    let g = term.grid();
    let mut s = String::new();
    let mut cols = vec![];
    for x in 0..g.columns() {
        let c = &g[line][Column(x)];
        if c.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        s.push(c.c);
        cols.push(x);
    }
    (s, cols)
}

/// The cursor's line as the input method's surrounding text, so input methods that edit
/// what was typed in place (fcitx5 Unikey/Bamboo in surrounding mode) can read the word
/// before the cursor; what they delete goes to the program as DEL. Hidden while a
/// selection is shown or the view is scrolled back (the cursor is not where the user looks).
pub fn surrounding(term: &Term<Proxy>) -> Option<w11ui::textinput::Surrounding> {
    let g = term.grid();
    if g.display_offset() != 0
        || term.selection.is_some()
        || !term.mode().contains(TermMode::SHOW_CURSOR)
    {
        return None;
    }
    let cur = g.cursor.point;
    let mut text = String::new();
    let mut before = 0; // chars before the cursor
    let mut last = 0; // chars up to the last non-blank cell or the cursor
    let mut n = 0;
    for x in 0..g.columns() {
        let c = &g[cur.line][Column(x)];
        if x == cur.column.0 {
            before = n;
            last = last.max(n);
        }
        if c.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        text.push(if c.c == '\0' { ' ' } else { c.c });
        n += 1;
        for z in c.zerowidth().into_iter().flatten() {
            text.push(*z);
            n += 1;
        }
        if c.c != ' ' && c.c != '\0' {
            last = last.max(n);
        }
    }
    if cur.column.0 >= g.columns() {
        before = n;
        last = n;
    }
    let text: String = text.chars().take(last).collect();
    Some(w11ui::textinput::Surrounding::new(&text, before, before))
}

fn url_regex() -> &'static regex::Regex {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r#"(?:https?|ftp|file)://[^\s<>"'`\x00-\x1f]+|www\.[A-Za-z0-9-]+\.[^\s<>"'`]+"#,
        )
        .unwrap()
    })
}

/// Link under a cell: OSC 8 hyperlink first, then a URL in the text. Returns (uri, columns).
fn link_at(term: &Term<Proxy>, p: Point) -> Option<(String, std::ops::Range<usize>)> {
    let g = term.grid();
    if p.line < g.topmost_line() || p.line > g.bottommost_line() {
        return None;
    }
    if let Some(h) = g[p.line][p.column].hyperlink() {
        let uri = h.uri().to_owned();
        let row = &g[p.line];
        let same = |x: usize| row[Column(x)].hyperlink().is_some_and(|o| o.uri() == uri);
        let (mut a, mut b) = (p.column.0, p.column.0);
        while a > 0 && same(a - 1) {
            a -= 1;
        }
        while b + 1 < g.columns() && same(b + 1) {
            b += 1;
        }
        return Some((uri, a..b + 1));
    }
    let (text, cols) = line_text(term, p.line);
    for m in url_regex().find_iter(&text) {
        let mut s = m.as_str();
        // trailing punctuation is usually not part of the link
        while let Some(c) = s.chars().last() {
            if ".,;:!?)]}>'\"".contains(c) && !(c == ')' && s.contains('(')) {
                s = &s[..s.len() - c.len_utf8()];
            } else {
                break;
            }
        }
        let a = text[..m.start()].chars().count();
        let b = a + s.chars().count();
        let (ca, cb) = (
            cols.get(a).copied()?,
            cols.get(b.saturating_sub(1)).copied()?,
        );
        if (ca..=cb).contains(&p.column.0) {
            let uri = if s.starts_with("www.") {
                format!("https://{s}")
            } else {
                s.to_owned()
            };
            return Some((uri, ca..cb + 1));
        }
    }
    None
}

fn mouse_report(
    s: &Session,
    mode: TermMode,
    button: u8,
    pressed: bool,
    motion: bool,
    col: usize,
    row: usize,
    mods: Modifiers,
) {
    let mut b = button;
    if motion {
        b += 32;
    }
    if mods.shift {
        b += 4;
    }
    if mods.alt {
        b += 8;
    }
    if mods.ctrl {
        b += 16;
    }
    if mode.contains(TermMode::SGR_MOUSE) {
        s.write(
            format!(
                "\x1b[<{};{};{}{}",
                b,
                col + 1,
                row + 1,
                if pressed { 'M' } else { 'm' }
            )
            .into_bytes(),
        );
        return;
    }
    let b = if pressed { b } else { 3 + (b & !3 & !64) };
    let mut out = b"\x1b[M".to_vec();
    out.push(32 + b);
    for v in [col + 1, row + 1] {
        let v = 32 + v;
        if mode.contains(TermMode::UTF8_MOUSE) {
            if let Some(c) = char::from_u32(v as u32) {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        } else if v > 255 {
            return;
        } else {
            out.push(v as u8);
        }
    }
    s.write(out);
}

/// Draw the pane and handle its mouse input.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    s: &Session,
    st: &mut PaneView,
    focused: bool,
    m: &Metrics,
    scheme: &Scheme,
    search: Option<&mut Search>,
    copy_on_select: bool,
    opacity: f32,
) -> PaneOut {
    let mut out = PaneOut::default();
    let ctx = ui.ctx().clone();
    let id = ui.scope_id().with(("pane", s.id));
    let resp = ui.interact(rect, id, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    let size = m.grid_size(rect);
    let origin = pos2(rect.min.x + PADDING, rect.min.y + PADDING);
    s.resize(
        size,
        (m.cell_w * ctx.pixels_per_point()) as u16,
        (m.cell_h * ctx.pixels_per_point()) as u16,
    );

    let mut term = s.term.lock();
    let mode = *term.mode();
    let (events, mods, hover, latest) = ctx.input(|i| {
        (
            i.events.clone(),
            i.modifiers,
            i.pointer.hover_pos(),
            i.pointer.latest_pos(),
        )
    });
    let hover = hover.filter(|p| rect.contains(*p));
    let offset = term.grid().display_offset();
    let history = term.grid().history_size();

    // ---- mouse -------------------------------------------------------------------------
    let sb_rect = Rect::from_min_max(
        pos2(rect.max.x - SCROLLBAR_W - 2.0, rect.min.y + 2.0),
        pos2(rect.max.x - 2.0, rect.max.y - 2.0),
    );
    let on_scrollbar = hover.is_some_and(|p| p.x >= sb_rect.min.x)
        && history > 0
        && !mode.contains(TermMode::ALT_SCREEN);
    let report = mode.intersects(TermMode::MOUSE_MODE) && !mods.shift;
    let mut link_hover = None;
    if let Some(p) = hover {
        let (pt, _, _, _) = point_at(m, origin, size, offset, p);
        if mods.command && !report {
            link_hover = link_at(&term, pt).map(|(u, r)| (pt.line, r, u));
        }
    }
    for ev in &events {
        match ev {
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } if rect.contains(*pos)
                || (!pressed
                    && (st.selecting
                        || st.report_button.is_some()
                        || st.scrollbar_drag.is_some())) =>
            {
                if *pressed {
                    out.clicked = true;
                }
                let (pt, side, col, row) = point_at(m, origin, size, offset, *pos);
                if *pressed && on_scrollbar && *button == PointerButton::Primary {
                    st.scrollbar_drag = Some((pos.y, offset));
                    continue;
                }
                if !*pressed && st.scrollbar_drag.take().is_some() {
                    continue;
                }
                if report && !(modifiers.command && link_hover.is_some()) {
                    let b = match button {
                        PointerButton::Primary => 0,
                        PointerButton::Middle => 1,
                        PointerButton::Secondary => 2,
                        _ => continue,
                    };
                    mouse_report(s, mode, b, *pressed, false, col, row, *modifiers);
                    st.report_button = if *pressed { Some(b) } else { None };
                    st.last_report = Some((col, row));
                    continue;
                }
                if *button != PointerButton::Primary {
                    continue;
                }
                if *pressed {
                    if modifiers.command {
                        if let Some((u, _)) = link_at(&term, pt) {
                            out.open_link = Some(u);
                            continue;
                        }
                    }
                    let now = Instant::now();
                    st.clicks = match st.last_click {
                        Some((t, p0))
                            if now - t < Duration::from_millis(400) && p0.distance(*pos) < 6.0 =>
                        {
                            st.clicks % 3 + 1
                        }
                        _ => 1,
                    };
                    st.last_click = Some((now, *pos));
                    if modifiers.shift && st.clicks == 1 && term.selection.is_some() {
                        if let Some(sel) = term.selection.as_mut() {
                            sel.update(pt, side);
                        }
                    } else {
                        let ty = match st.clicks {
                            2 => SelectionType::Semantic,
                            3 => SelectionType::Lines,
                            _ if modifiers.alt => SelectionType::Block,
                            _ => SelectionType::Simple,
                        };
                        term.selection = Some(Selection::new(ty, pt, side));
                    }
                    st.selecting = true;
                } else if st.selecting {
                    st.selecting = false;
                    if term.selection.as_ref().is_some_and(|s| s.is_empty()) {
                        term.selection = None;
                    }
                    if copy_on_select {
                        out.copy = term.selection_to_string().filter(|t| !t.is_empty());
                    }
                }
            }
            Event::PointerMoved(p) => {
                if let Some((y0, off0)) = st.scrollbar_drag {
                    let track = sb_rect.height().max(1.0);
                    let total = (history + size.rows) as f32;
                    let lines = ((y0 - p.y) / track * total).round() as i32;
                    let target = (off0 as i32 + lines).clamp(0, history as i32);
                    term.scroll_display(Scroll::Delta(target - offset as i32));
                    continue;
                }
                if report {
                    let tracks = mode.contains(TermMode::MOUSE_MOTION)
                        || (mode.contains(TermMode::MOUSE_DRAG) && st.report_button.is_some());
                    if tracks && rect.contains(*p) {
                        let (_, _, col, row) = point_at(m, origin, size, offset, *p);
                        if st.last_report != Some((col, row)) {
                            st.last_report = Some((col, row));
                            mouse_report(
                                s,
                                mode,
                                st.report_button.unwrap_or(3),
                                true,
                                true,
                                col,
                                row,
                                mods,
                            );
                        }
                    }
                } else if st.selecting {
                    let (pt, side, _, _) = point_at(m, origin, size, offset, *p);
                    if let Some(sel) = term.selection.as_mut() {
                        sel.update(pt, side);
                    }
                }
            }
            Event::MouseWheel {
                unit,
                delta,
                modifiers,
                ..
            } if hover.is_some() => {
                if modifiers.command && !report {
                    if delta.y > 0.0 {
                        out.zoom += 1;
                    } else if delta.y < 0.0 {
                        out.zoom -= 1;
                    }
                    continue;
                }
                let lines = match unit {
                    egui::MouseWheelUnit::Line => delta.y,
                    egui::MouseWheelUnit::Page => delta.y * size.rows as f32,
                    egui::MouseWheelUnit::Point => delta.y / m.cell_h,
                };
                st.scroll_acc += lines
                    * if matches!(unit, egui::MouseWheelUnit::Line) {
                        3.0
                    } else {
                        1.0
                    };
                let n = st.scroll_acc.trunc() as i32;
                st.scroll_acc -= n as f32;
                if n == 0 {
                    continue;
                }
                if report {
                    let (_, _, col, row) = point_at(m, origin, size, offset, hover.unwrap());
                    for _ in 0..n.abs() {
                        mouse_report(
                            s,
                            mode,
                            if n > 0 { 64 } else { 65 },
                            true,
                            false,
                            col,
                            row,
                            *modifiers,
                        );
                    }
                } else if mode.contains(TermMode::ALT_SCREEN)
                    && mode.contains(TermMode::ALTERNATE_SCROLL)
                {
                    let app = mode.contains(TermMode::APP_CURSOR);
                    let seq = match (n > 0, app) {
                        (true, true) => "\x1bOA",
                        (true, false) => "\x1b[A",
                        (false, true) => "\x1bOB",
                        (false, false) => "\x1b[B",
                    };
                    s.write(seq.repeat(n.unsigned_abs() as usize).into_bytes());
                } else {
                    term.scroll_display(Scroll::Delta(n));
                    st.scrollbar_shown = Some(Instant::now());
                }
            }
            _ => {}
        }
    }
    // keep selecting while the pointer is above / below the pane
    if st.selecting {
        if let Some(p) = latest {
            let d = if p.y < rect.min.y {
                1
            } else if p.y > rect.max.y {
                -1
            } else {
                0
            };
            if d != 0 {
                term.scroll_display(Scroll::Delta(d));
                let offset = term.grid().display_offset();
                let (pt, side, _, _) = point_at(m, origin, size, offset, p);
                if let Some(sel) = term.selection.as_mut() {
                    sel.update(pt, side);
                }
                ctx.request_repaint_after(Duration::from_millis(40));
            }
        }
    }
    if link_hover.is_some() {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    } else if hover.is_some() && !on_scrollbar && st.scrollbar_drag.is_none() {
        ctx.set_cursor_icon(CursorIcon::Text);
    }

    // ---- paint -------------------------------------------------------------------------
    let bg = colors::slot(scheme, term.colors(), NamedColor::Background as usize);
    // only the default background is see-through; colored cells stay opaque
    painter.rect_filled(rect, 0.0, bg.gamma_multiply(opacity));
    let accent = ui.visuals().selection.stroke.color;
    let sel_bg = blend(bg, accent, if scheme.dark { 0.45 } else { 0.32 });
    let match_bg = blend(bg, Color32::from_rgb(0xC9, 0xA2, 0x27), 0.55);
    let cur_match_bg = blend(bg, accent, 0.85);

    // search matches in view
    let mut matches: Vec<Match> = vec![];
    let mut current = None;
    if let Some(se) = search {
        se.rebuild();
        current = se.current.clone();
        if let Some(re) = se.regex.as_mut() {
            let g = term.grid();
            let off = g.display_offset() as i32;
            let start = Point::new(Line(-off), Column(0));
            let end = Point::new(Line(g.screen_lines() as i32 - 1 - off), g.last_column());
            matches = RegexIter::new(start, end, Direction::Right, &term, re)
                .take(500)
                .collect();
        }
    }

    let content = term.renderable_content();
    let off = content.display_offset as i32;
    let sel = content.selection;
    let cursor = content.cursor;
    let tcolors = content.colors;
    let blink_on = {
        let blink = term.cursor_style().blinking && focused;
        if blink {
            let t0 = *st.blink_epoch.get_or_insert_with(Instant::now);
            let ms = t0.elapsed().as_millis() as u64;
            // blink for a while after the last input, then stay on (like Windows Terminal)
            if ms > 15_000 {
                true
            } else {
                ctx.request_repaint_after(Duration::from_millis(530 - ms % 530));
                (ms / 530) % 2 == 0
            }
        } else {
            true
        }
    };
    let row_y = |r: usize| origin.y + r as f32 * m.cell_h;
    let col_x = |c: usize| origin.x + c as f32 * m.cell_w;
    let text_dy = (m.cell_h - m.row_h) / 2.0;

    // collect cells per row
    struct C {
        c: char,
        zw: Option<Vec<char>>,
        fg: Color32,
        bg: Color32,
        flags: Flags,
        ul: Option<Color32>,
    }
    let mut rows: Vec<Vec<C>> = (0..size.rows)
        .map(|_| Vec::with_capacity(size.cols))
        .collect();
    for ind in content.display_iter {
        let r = (ind.point.line.0 + off) as usize;
        if r >= rows.len() {
            continue;
        }
        let cell = ind.cell;
        let f = cell.flags;
        let bold = f.contains(Flags::BOLD);
        let mut fg = colors::resolve(scheme, tcolors, cell.fg, bold, f.contains(Flags::DIM));
        let mut cbg = colors::resolve(scheme, tcolors, cell.bg, false, false);
        if f.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut cbg);
        }
        let p = ind.point;
        if matches.iter().any(|mt| mt.contains(&p)) {
            cbg = if current.as_ref().is_some_and(|c| c.contains(&p)) {
                cur_match_bg
            } else {
                match_bg
            };
        }
        if sel.is_some_and(|s| s.contains(p)) {
            cbg = sel_bg;
        }
        if f.contains(Flags::HIDDEN) {
            fg = cbg;
        }
        let ul = cell
            .underline_color()
            .map(|u| colors::resolve(scheme, tcolors, u, false, false));
        rows[r].push(C {
            c: cell.c,
            zw: cell.zerowidth().map(|z| z.to_vec()),
            fg,
            bg: cbg,
            flags: f,
            ul,
        });
    }

    // cursor
    let cur_row = (cursor.point.line.0 + off) as usize;
    let cur_col = cursor.point.column.0;
    let cursor_visible = cursor.shape != CursorShape::Hidden && cur_row < size.rows && offset == 0;
    let wide_cursor = rows
        .get(cur_row)
        .and_then(|r| r.get(cur_col))
        .is_some_and(|c| c.flags.contains(Flags::WIDE_CHAR));
    let cur_rect = Rect::from_min_size(
        pos2(col_x(cur_col), row_y(cur_row)),
        vec2(m.cell_w * if wide_cursor { 2.0 } else { 1.0 }, m.cell_h),
    );
    st.cursor_rect = Some(cur_rect);
    let cursor_color = colors::slot(scheme, tcolors, NamedColor::Cursor as usize);
    let block = focused
        && blink_on
        && cursor_visible
        && cursor.shape == CursorShape::Block
        && st.preedit.is_empty();

    for (r, cells) in rows.iter().enumerate() {
        let y = row_y(r);
        // backgrounds
        let mut x = 0;
        while x < cells.len() {
            let b = cells[x].bg;
            let mut e = x + 1;
            while e < cells.len() && cells[e].bg == b {
                e += 1;
            }
            if b != bg {
                let x1 = if e == cells.len() && b == sel_bg {
                    col_x(e)
                } else {
                    col_x(e)
                };
                painter.rect_filled(
                    Rect::from_min_max(pos2(col_x(x), y), pos2(x1, y + m.cell_h)),
                    0.0,
                    b,
                );
            }
            x = e;
        }
        if block && r == cur_row {
            painter.rect_filled(cur_rect, 0.0, cursor_color);
        }
        // text: runs of plain cells with one style; other glyphs one by one in their cells
        let mut x = 0;
        while x < cells.len() {
            let c = &cells[x];
            if c.flags.contains(Flags::WIDE_CHAR_SPACER) || c.c == ' ' || c.c == '\0' {
                x += 1;
                continue;
            }
            let on_cursor = |i: usize| block && r == cur_row && i == cur_col;
            let fg_of = |i: usize| if on_cursor(i) { bg } else { cells[i].fg };
            let style = |i: usize| (fg_of(i), cells[i].flags & (Flags::BOLD | Flags::ITALIC));
            let simple = |ch: char, cell: &C| {
                ch.is_ascii_graphic() && cell.zw.is_none() && !cell.flags.contains(Flags::WIDE_CHAR)
            };
            if !simple(c.c, c) && c.zw.is_none() {
                let cw = m.cell_w
                    * if c.flags.contains(Flags::WIDE_CHAR) {
                        2.0
                    } else {
                        1.0
                    };
                let cell = Rect::from_min_size(pos2(col_x(x), y), vec2(cw, m.cell_h));
                if crate::boxdraw::draw(&painter, cell, c.c, fg_of(x), ctx.pixels_per_point()) {
                    x += 1;
                    continue;
                }
            }
            let mut text = String::new();
            let mut e = x;
            if simple(c.c, c) {
                let st0 = style(x);
                while e < cells.len()
                    && (simple(cells[e].c, &cells[e]) || cells[e].c == ' ')
                    && style(e) == st0
                {
                    text.push(cells[e].c);
                    e += 1;
                }
                let t = text.trim_end();
                text.truncate(t.len());
            } else {
                text.push(c.c);
                if let Some(z) = &c.zw {
                    text.extend(z.iter());
                }
                e = x + 1;
            }
            let (fg, fl) = style(x);
            let (font, fake_italic) = fonts::font(
                m.size,
                fl.contains(Flags::BOLD),
                fl.contains(Flags::ITALIC),
                m.faces,
                m.ready,
            );
            let mut job = egui::text::LayoutJob::single_section(
                text,
                egui::TextFormat {
                    font_id: font,
                    color: fg,
                    italics: fake_italic,
                    ..Default::default()
                },
            );
            job.wrap.max_width = f32::INFINITY;
            let g = painter.layout_job(job);
            let mut pos = pos2(col_x(x), y + text_dy);
            if e == x + 1 && !simple(c.c, c) {
                // center a lone glyph in its cell(s); shrink it if it is too wide
                let cells_w = m.cell_w
                    * if c.flags.contains(Flags::WIDE_CHAR) {
                        2.0
                    } else {
                        1.0
                    };
                let gw = g.size().x;
                if gw > cells_w * 1.05 && gw > 0.0 {
                    let k = cells_w / gw;
                    let (font, fi) = fonts::font(
                        m.size * k,
                        fl.contains(Flags::BOLD),
                        fl.contains(Flags::ITALIC),
                        m.faces,
                        m.ready,
                    );
                    let mut job = egui::text::LayoutJob::single_section(
                        c.c.to_string(),
                        egui::TextFormat {
                            font_id: font,
                            color: fg,
                            italics: fi,
                            ..Default::default()
                        },
                    );
                    job.wrap.max_width = f32::INFINITY;
                    let g2 = painter.layout_job(job);
                    let p2 = pos2(
                        col_x(x) + (cells_w - g2.size().x) / 2.0,
                        y + (m.cell_h - g2.size().y) / 2.0,
                    );
                    painter.galley(p2, g2, fg);
                    x = e;
                    continue;
                }
                pos.x += ((cells_w - gw) / 2.0).max(0.0);
            }
            painter.galley(pos, g, fg);
            x = e;
        }
        // underline, strikeout
        for (i, c) in cells.iter().enumerate() {
            let f = c.flags;
            let x0 = col_x(i);
            let w = m.cell_w
                * if f.contains(Flags::WIDE_CHAR) {
                    2.0
                } else {
                    1.0
                };
            let col = c.ul.unwrap_or(c.fg);
            let base = y + m.cell_h - 2.0;
            if f.contains(Flags::DOUBLE_UNDERLINE) {
                painter.hline(x0..=x0 + w, base - 2.0, Stroke::new(1.0, col));
                painter.hline(x0..=x0 + w, base, Stroke::new(1.0, col));
            } else if f.contains(Flags::UNDERCURL) {
                let n = 4;
                let pts: Vec<egui::Pos2> = (0..=n)
                    .map(|k| {
                        pos2(
                            x0 + w * k as f32 / n as f32,
                            base - if k % 2 == 0 { 0.0 } else { 2.0 },
                        )
                    })
                    .collect();
                painter.add(egui::Shape::line(pts, Stroke::new(1.0, col)));
            } else if f.contains(Flags::DOTTED_UNDERLINE) || f.contains(Flags::DASHED_UNDERLINE) {
                painter.hline(x0..=x0 + w * 0.5, base, Stroke::new(1.0, col));
            } else if f.contains(Flags::UNDERLINE) {
                painter.hline(x0..=x0 + w, base, Stroke::new(1.0, col));
            }
            if f.contains(Flags::STRIKEOUT) {
                painter.hline(x0..=x0 + w, y + m.cell_h / 2.0, Stroke::new(1.0, c.fg));
            }
        }
    }
    // link under the pointer (Ctrl held)
    if let Some((line, cols, _)) = &link_hover {
        let r = (line.0 + off) as usize;
        if r < size.rows {
            let y = row_y(r) + m.cell_h - 1.5;
            painter.hline(
                col_x(cols.start)..=col_x(cols.end),
                y,
                Stroke::new(1.0, accent),
            );
        }
    }
    // cursor (non-block shapes, unfocused)
    if cursor_visible && st.preedit.is_empty() {
        let s1 = (1.6 * ctx.pixels_per_point()).round() / ctx.pixels_per_point();
        if !focused {
            painter.rect_stroke(
                cur_rect.shrink(0.5),
                0.0,
                Stroke::new(1.0, cursor_color),
                egui::StrokeKind::Inside,
            );
        } else if blink_on {
            match cursor.shape {
                CursorShape::Beam => {
                    painter.rect_filled(
                        Rect::from_min_size(cur_rect.min, vec2(s1.max(1.0), m.cell_h)),
                        0.0,
                        cursor_color,
                    );
                }
                CursorShape::Underline => {
                    painter.rect_filled(
                        Rect::from_min_max(
                            pos2(cur_rect.min.x, cur_rect.max.y - s1 - 0.5),
                            cur_rect.max,
                        ),
                        0.0,
                        cursor_color,
                    );
                }
                CursorShape::HollowBlock => {
                    painter.rect_stroke(
                        cur_rect.shrink(0.5),
                        0.0,
                        Stroke::new(1.0, cursor_color),
                        egui::StrokeKind::Inside,
                    );
                }
                _ => {}
            }
        }
    }
    // preedit of the input method, drawn over the cursor position
    if !st.preedit.is_empty() && focused && cur_row < size.rows {
        let (font, _) = fonts::font(m.size, false, false, m.faces, m.ready);
        let fg = colors::slot(scheme, tcolors, NamedColor::Foreground as usize);
        let g = painter.layout_no_wrap(st.preedit.clone(), font, fg);
        let r = Rect::from_min_size(cur_rect.min, vec2(g.size().x.max(m.cell_w), m.cell_h));
        painter.rect_filled(r, 0.0, bg);
        painter.galley(pos2(r.min.x, r.min.y + text_dy), g, fg);
        painter.hline(r.x_range(), r.max.y - 1.0, Stroke::new(1.0, fg));
        painter.rect_filled(
            Rect::from_min_size(pos2(r.max.x, r.min.y), vec2(1.5, m.cell_h)),
            0.0,
            cursor_color,
        );
    }

    // scrollbar: thin thumb, shown when hovering or right after scrolling
    if history > 0 && !mode.contains(TermMode::ALT_SCREEN) {
        let recent = st
            .scrollbar_shown
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1200));
        let near = hover.is_some_and(|p| p.x > rect.max.x - 40.0);
        if near || recent || st.scrollbar_drag.is_some() || offset > 0 {
            let total = (history + size.rows) as f32;
            let h = (sb_rect.height() * size.rows as f32 / total).max(24.0);
            let top_frac = (history - offset) as f32 / total;
            let y = sb_rect.min.y
                + (sb_rect.height() - h)
                    * (top_frac / ((total - size.rows as f32) / total)).clamp(0.0, 1.0);
            let wide = on_scrollbar || st.scrollbar_drag.is_some();
            let w = if wide { 6.0 } else { 3.0 };
            let thumb = Rect::from_min_size(pos2(sb_rect.max.x - w - 1.0, y), vec2(w, h));
            let col = if scheme.dark {
                Color32::from_white_alpha(if wide { 130 } else { 80 })
            } else {
                Color32::from_black_alpha(if wide { 120 } else { 70 })
            };
            painter.rect_filled(thumb, w / 2.0, col);
            if recent {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
    }
    drop(term);

    // context menu (right click, unless a program wants the mouse)
    if !report {
        let link = hover.and_then(|p| {
            let term = s.term.lock();
            let (pt, _, _, _) = point_at(m, origin, size, term.grid().display_offset(), p);
            link_at(&term, pt).map(|(u, _)| u)
        });
        let has_sel = s
            .term
            .lock()
            .selection
            .as_ref()
            .is_some_and(|x| !x.is_empty());
        resp.context_menu(|ui| {
            use w11ui::icons::Icon;
            w11ui::ctxmenu::begin(ui);
            let mut pick = |ui: &mut Ui, a: MenuAction| {
                out.menu = Some(a);
                ui.close();
            };
            let link = ui.ctx().data_mut(|d| {
                let k = egui::Id::unique(("wt-menu-link", s.id));
                if link.is_some() && d.get_temp::<Option<String>>(k).is_none() {
                    d.insert_temp(k, link.clone());
                }
                d.get_temp::<Option<String>>(k).flatten()
            });
            if let Some(u) = link {
                if w11ui::ctxmenu::item(
                    ui,
                    Some(Icon::Open),
                    &tr!("menu.open_link"),
                    "Ctrl+Click",
                    true,
                )
                .clicked()
                {
                    pick(ui, MenuAction::OpenLink(u.clone()));
                }
                if w11ui::ctxmenu::item(ui, Some(Icon::Link), &tr!("menu.copy_link"), "", true)
                    .clicked()
                {
                    pick(ui, MenuAction::CopyLink(u));
                }
                w11ui::ctxmenu::separator(ui);
            }
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::Copy),
                &tr!("menu.copy"),
                "Ctrl+Shift+C",
                has_sel,
            )
            .clicked()
            {
                pick(ui, MenuAction::Copy);
            }
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::Paste),
                &tr!("menu.paste"),
                "Ctrl+Shift+V",
                true,
            )
            .clicked()
            {
                pick(ui, MenuAction::Paste);
            }
            if w11ui::ctxmenu::item(ui, None, &tr!("menu.select_all"), "Ctrl+Shift+A", true)
                .clicked()
            {
                pick(ui, MenuAction::SelectAll);
            }
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::Search),
                &tr!("menu.find"),
                "Ctrl+Shift+F",
                true,
            )
            .clicked()
            {
                pick(ui, MenuAction::Find);
            }
            w11ui::ctxmenu::separator(ui);
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::ViewDetails),
                &tr!("menu.split_right"),
                "Alt+Shift++",
                true,
            )
            .clicked()
            {
                pick(ui, MenuAction::SplitRight);
            }
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::PreviewPane),
                &tr!("menu.split_down"),
                "Alt+Shift+-",
                true,
            )
            .clicked()
            {
                pick(ui, MenuAction::SplitDown);
            }
            w11ui::ctxmenu::separator(ui);
            if w11ui::ctxmenu::item(ui, Some(Icon::Delete), &tr!("menu.clear"), "", true).clicked()
            {
                pick(ui, MenuAction::Clear);
            }
            if w11ui::ctxmenu::item(
                ui,
                Some(Icon::Close),
                &tr!("menu.close_pane"),
                "Ctrl+Shift+W",
                true,
            )
            .clicked()
            {
                pick(ui, MenuAction::ClosePane);
            }
        });
        if !resp.context_menu_opened() {
            ui.ctx()
                .data_mut(|d| d.remove::<Option<String>>(egui::Id::unique(("wt-menu-link", s.id))));
        }
    }
    out
}

/// Bytes for a key press, or None if the key is not for the terminal.
pub fn key_bytes(key: Key, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let m = 1 + mods.shift as u8 + 2 * mods.alt as u8 + 4 * mods.ctrl as u8;
    let app = mode.contains(TermMode::APP_CURSOR);
    let csi = |final_: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{final_}").into_bytes()
        } else if app {
            format!("\x1bO{final_}").into_bytes()
        } else {
            format!("\x1b[{final_}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[{n};{m}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3 = |final_: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{final_}").into_bytes()
        } else {
            format!("\x1bO{final_}").into_bytes()
        }
    };
    let esc = |mut v: Vec<u8>| {
        if mods.alt {
            v.insert(0, 0x1b);
        }
        v
    };
    Some(match key {
        Key::ArrowUp => csi('A'),
        Key::ArrowDown => csi('B'),
        Key::ArrowRight => csi('C'),
        Key::ArrowLeft => csi('D'),
        Key::Home => csi('H'),
        Key::End => csi('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => ss3('P'),
        Key::F2 => ss3('Q'),
        Key::F3 => ss3('R'),
        Key::F4 => ss3('S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Enter => esc(if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
            b"\r\n".to_vec()
        } else {
            b"\r".to_vec()
        }),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => esc(b"\t".to_vec()),
        Key::Backspace if mods.ctrl => esc(vec![0x08]),
        Key::Backspace => esc(vec![0x7f]),
        Key::Escape => esc(vec![0x1b]),
        _ if mods.ctrl && !mods.shift => {
            let b = match key {
                Key::Space | Key::Num2 => 0,
                Key::OpenBracket | Key::Num3 => 0x1b,
                Key::Backslash | Key::Num4 => 0x1c,
                Key::CloseBracket | Key::Num5 => 0x1d,
                Key::Num6 => 0x1e,
                Key::Slash | Key::Minus | Key::Num7 => 0x1f,
                Key::Num8 => 0x7f,
                k => {
                    let n = k.name();
                    let c = n.chars().next()?;
                    if n.len() == 1 && c.is_ascii_alphabetic() {
                        (c.to_ascii_uppercase() as u8) & 0x1f
                    } else {
                        return None;
                    }
                }
            };
            esc(vec![b])
        }
        _ => return None,
    })
}

/// Text to send for a paste: bracketed if the program asked for it.
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        // no escape characters inside, so the paste cannot end the bracket early
        let t: String = text
            .chars()
            .filter(|&c| c != '\x1b' && c != '\x03')
            .collect();
        format!("\x1b[200~{}\x1b[201~", t.replace("\r\n", "\n")).into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}
