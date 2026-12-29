//! One wterminal window: tabs in the title bar, split panes, shortcuts, dialogs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::{Column, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use egui::{Event, Key, Modifiers, Rect, Sense, Stroke, Ui, pos2, vec2};
use w11ui::dnd::{Dnd, DndEvent};
use w11ui::icons::Icon;
use w11ui::tabdrag::{Outcome, TabDrag};
use w11ui::tabs::{TabEvent, TabIcon};
use w11ui::textinput::TextInput;
use w11ui::{GlobalMenu, MenuItem};

use crate::colors::Scheme;
use crate::fonts::{self, Faces};
use crate::handoff::{self, Offer};
use crate::layout::{self, Dir, Node};
use crate::profiles::{self, Profile};
use crate::session::{Session, Size};
use crate::settings::{self, Cursor, Settings};
use crate::view::{self, MenuAction, Metrics, PaneView, Search};

const TAB_MIME: &str = "application/x-wterminal-tab";

pub struct Pane {
    pub s: Arc<Session>,
    pub view: PaneView,
    /// The shell exited with this (non-zero) code: show it until a key is pressed.
    pub exit_note: Option<i32>,
}

pub struct Tab {
    pub id: String,
    pub root: Node,
    pub focus: u64,
    /// Text size (zoom) of this tab only; a new tab starts with the size last set.
    pub font_size: f32,
}

#[derive(Clone, Debug, PartialEq)]
enum Confirm {
    Pane(u64),
    Tab(String),
    Window,
}

#[derive(Clone, Debug)]
enum Act {
    NewTab(Option<usize>),
    NewWindow,
    DuplicateTab,
    ClosePane,
    CloseTab(usize),
    NextTab(i32),
    GoTab(usize),
    Split(Option<bool>),
    Focus(Dir),
    Resize(Dir),
    Copy,
    Paste,
    SelectAll,
    Find,
    Zoom(i32),
    ZoomReset,
    Settings,
    About,
    Fullscreen,
    Scroll(Scroll),
    Clear,
    OpenLink(String),
    CopyText(String),
    OpenMenu,
    CloseTabActive,
    CloseWindow,
}

pub struct App {
    settings: Settings,
    settings_stamp: Option<std::time::SystemTime>,
    settings_checked: Instant,
    profiles: Vec<Profile>,
    panes: HashMap<u64, Pane>,
    tabs: Vec<Tab>,
    active: usize,
    next_tab: u64,
    font_size: f32,
    faces: Faces,
    fonts_for: Option<String>,
    dnd: Option<Dnd>,
    tabdrag: TabDrag,
    ti: Option<TextInput>,
    offer: Option<(String, Offer)>,
    search: Option<Search>,
    about: bool,
    settings_open: bool,
    mono_fonts: Option<Vec<String>>,
    confirm: Option<Confirm>,
    dont_ask: bool,
    paste_requested: bool,
    text_focus: bool,
    /// The input method just changed the text: its surrounding text is held back until the
    /// program has echoed the change (or a moment has passed), so it never reads a stale line.
    ime_hold: Option<(Instant, Option<String>)>,
    closing: bool,
    waiting_handoff: Option<Instant>,
    first_frame: bool,
    last_title: String,
    win_focused: bool,
    focused_pane: Option<u64>,
    area: Rect,
    pending: Vec<Act>,
    open_menu: bool,
    menu: Option<GlobalMenu<Act>>,
    /// receives the tabs asked for by a later `wterminal …`
    instance: Option<w11ui::instance::Instance>,
}

fn search_id() -> egui::Id {
    egui::Id::unique("wt-search-box")
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        settings: Settings,
        take: Option<PathBuf>,
        profile: Option<String>,
        cwd: Option<PathBuf>,
        command: Option<Vec<String>>,
    ) -> Self {
        let ctx = &cc.egui_ctx;
        w11ui::style::install(ctx, &w11ui::style::Options::default());
        // Ctrl+= / Ctrl+- / Ctrl+0 zoom the terminal text, not the whole window
        ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let instance = match w11ui::instance::Instance::listen(crate::APP_ID, ctx) {
            Ok(i) => Some(i),
            Err(e) => {
                eprintln!("instance: {e}");
                None
            }
        };
        let mut app = App {
            instance,
            font_size: settings.font_size,
            settings_stamp: Settings::stamp(),
            settings,
            settings_checked: Instant::now(),
            profiles: profiles::load(),
            panes: HashMap::new(),
            tabs: vec![],
            active: 0,
            next_tab: 1,
            faces: Faces::default(),
            fonts_for: None,
            dnd: None,
            tabdrag: TabDrag::new(TAB_MIME),
            ti: None,
            offer: None,
            search: None,
            about: false,
            settings_open: false,
            mono_fonts: None,
            confirm: None,
            dont_ask: false,
            paste_requested: false,
            ime_hold: None,
            text_focus: false,
            closing: false,
            waiting_handoff: None,
            first_frame: true,
            last_title: String::new(),
            win_focused: true,
            focused_pane: None,
            area: Rect::from_min_size(pos2(0.0, 40.0), vec2(1000.0, 600.0)),
            pending: vec![],
            open_menu: false,
            menu: match GlobalMenu::start(ctx) {
                Ok(m) => Some(m),
                Err(e) => {
                    eprintln!("DBusMenu: {e}");
                    None
                }
            },
        };
        app.apply_scheme_to_style(ctx);
        let mut ok = false;
        if let Some(p) = take {
            match app.receive(ctx, &p, usize::MAX) {
                Ok(()) => ok = true,
                Err(e) => eprintln!("take {}: {e}", p.display()),
            }
        }
        if !ok {
            app.launch(
                ctx,
                crate::Launch {
                    profile,
                    cwd,
                    command,
                },
            );
        }
        app
    }

    /// A tab for `wterminal [--profile] [--working-directory] [-e]`: the command, else the shell.
    fn launch(&mut self, ctx: &egui::Context, l: crate::Launch) {
        if let Some(cmd) = l.command
            && self.open_command(ctx, cmd, l.cwd.clone())
        {
            return;
        }
        let idx = l.profile.and_then(|n| {
            self.profiles
                .iter()
                .position(|p| p.name == n || p.program == n)
        });
        self.open_tab(ctx, idx, l.cwd);
    }

    // ---- helpers --------------------------------------------------------------------------

    fn scheme(&self, ctx: &egui::Context) -> Scheme {
        let s = &self.settings;
        crate::colors::effective(s.scheme, ctx.global_style().visuals.dark_mode, s.bg, s.fg)
    }

    /// The active tab flows into the terminal: window background = terminal background.
    fn apply_scheme_to_style(&self, ctx: &egui::Context) {
        let s = self.settings.scheme;
        for (theme, dark, default) in [
            (egui::Theme::Dark, true, egui::Visuals::dark().panel_fill),
            (egui::Theme::Light, false, egui::Visuals::light().panel_fill),
        ] {
            let sc = s.scheme(dark);
            // only when the scheme is as dark as the theme: a light terminal in a dark window
            // keeps the window's own colors
            // Aubergine and a chosen background color only the terminal itself; the tab strip
            // keeps the window's colors
            let fill = if sc.dark == dark
                && s != crate::colors::SchemeChoice::Aubergine
                && self.settings.bg.is_none()
            {
                sc.bg
            } else {
                default
            };
            ctx.style_mut_of(theme, |st| st.visuals.panel_fill = fill);
        }
    }

    /// Menu bar under the tabs, with the same menus as the Global Menu.
    fn menu_bar(&mut self, ui: &mut Ui, items: &[MenuItem<Act>]) {
        let mut out = vec![];
        egui::Panel::top("menubar")
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    // no sidebar: 12 at both ends, like notepad's menu bar
                    .inner_margin(w11ui::tokens::margin_bar_single()),
            )
            .show_separator_line(true)
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    for m in items {
                        ui.menu_button(m.label.replace('_', ""), |ui| {
                            w11ui::ctxmenu::begin(ui);
                            menu_entries(ui, &m.children, &mut out);
                        });
                    }
                });
            });
        self.pending.extend(out);
    }

    fn opacity(&self) -> f32 {
        f32::from(self.settings.opacity.clamp(10, 100)) / 100.0
    }

    fn default_profile(&self) -> usize {
        self.profiles
            .iter()
            .position(|p| p.name == self.settings.default_profile)
            .unwrap_or(0)
    }

    /// Cell metrics of the tab shown (each tab has its own zoom).
    fn metrics(&self, ctx: &egui::Context) -> Metrics {
        let size = self
            .tabs
            .get(self.active)
            .map_or(self.font_size, |t| t.font_size);
        Metrics::new(ctx, size, self.faces)
    }

    /// Cell metrics of a tab about to open (it starts with the size last set).
    fn new_tab_metrics(&self, ctx: &egui::Context) -> Metrics {
        Metrics::new(ctx, self.font_size, self.faces)
    }

    fn focused(&self) -> Option<&Pane> {
        let t = self.tabs.get(self.active)?;
        self.panes.get(&t.focus)
    }

    fn focused_session(&self) -> Option<Arc<Session>> {
        self.focused().map(|p| p.s.clone())
    }

    fn spawn(
        &mut self,
        ctx: &egui::Context,
        profile: usize,
        cwd: Option<PathBuf>,
        size: Size,
    ) -> Option<u64> {
        let p = self
            .profiles
            .get(profile)
            .cloned()
            .unwrap_or_else(|| self.profiles[0].clone());
        self.spawn_command(ctx, p.command(cwd), &p.name, size)
    }

    fn spawn_command(
        &mut self,
        ctx: &egui::Context,
        cmd: crate::pty::Command,
        name: &str,
        size: Size,
    ) -> Option<u64> {
        let scheme = self.scheme(ctx);
        match Session::spawn(
            ctx,
            &cmd,
            name,
            size,
            &self.settings.session_options(),
            &scheme,
        ) {
            Ok(s) => {
                let id = s.id;
                self.panes.insert(
                    id,
                    Pane {
                        s,
                        view: PaneView::default(),
                        exit_note: None,
                    },
                );
                Some(id)
            }
            Err(e) => {
                eprintln!("{}: {e}", cmd.program);
                None
            }
        }
    }

    fn current_cwd(&self) -> Option<PathBuf> {
        if !self.settings.inherit_cwd {
            return None;
        }
        self.focused().and_then(|p| p.s.pty.cwd())
    }

    fn open_tab(&mut self, ctx: &egui::Context, profile: Option<usize>, cwd: Option<PathBuf>) {
        let profile = profile.unwrap_or_else(|| self.default_profile());
        let size = self.new_tab_metrics(ctx).grid_size(self.area);
        if let Some(id) = self.spawn(ctx, profile, cwd, size) {
            let tid = format!("t{}", self.next_tab);
            self.next_tab += 1;
            self.tabs.push(Tab {
                id: tid,
                root: Node::Leaf(id),
                focus: id,
                font_size: self.font_size,
            });
            self.active = self.tabs.len() - 1;
        }
    }

    /// A tab running `cmd` (from `-e`) instead of a shell.
    fn open_command(
        &mut self,
        ctx: &egui::Context,
        mut cmd: Vec<String>,
        cwd: Option<PathBuf>,
    ) -> bool {
        let program = cmd.remove(0);
        let name = std::path::Path::new(&program)
            .file_name()
            .map_or_else(|| program.clone(), |n| n.to_string_lossy().into_owned());
        let size = self.new_tab_metrics(ctx).grid_size(self.area);
        let Some(id) = self.spawn_command(
            ctx,
            crate::pty::Command {
                program,
                args: cmd,
                login: false,
                cwd,
            },
            &name,
            size,
        ) else {
            return false;
        };
        let tid = format!("t{}", self.next_tab);
        self.next_tab += 1;
        self.tabs.push(Tab {
            id: tid,
            root: Node::Leaf(id),
            focus: id,
            font_size: self.font_size,
        });
        self.active = self.tabs.len() - 1;
        true
    }

    fn profile_index(&self, name: &str) -> Option<usize> {
        self.profiles.iter().position(|p| p.name == name)
    }

    fn split(&mut self, ctx: &egui::Context, side_by_side: Option<bool>) {
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let focus = t.focus;
        let mut rects = vec![];
        t.root.rects(self.area, &mut rects);
        let r = rects
            .iter()
            .find(|(id, _)| *id == focus)
            .map_or(self.area, |x| x.1);
        let sbs = side_by_side.unwrap_or(r.width() >= r.height());
        let half = if sbs {
            Rect::from_min_size(r.min, vec2(r.width() / 2.0, r.height()))
        } else {
            Rect::from_min_size(r.min, vec2(r.width(), r.height() / 2.0))
        };
        let size = self.metrics(ctx).grid_size(half);
        let prof = self
            .focused()
            .and_then(|p| self.profile_index(&p.s.profile));
        let cwd = self.focused().and_then(|p| p.s.pty.cwd());
        if let Some(id) = self.spawn(
            ctx,
            prof.unwrap_or_else(|| self.default_profile()),
            cwd,
            size,
        ) {
            let t = &mut self.tabs[self.active];
            t.root.split(focus, id, sbs);
            t.focus = id;
        }
    }

    fn busy_in(&self, ids: &[u64]) -> Option<String> {
        ids.iter()
            .filter_map(|id| self.panes.get(id))
            .find(|p| p.s.exit_code().is_none() && p.s.pty.busy())
            .map(|p| p.s.pty.foreground_name().unwrap_or_default())
    }

    fn close_pane(&mut self, ctx: &egui::Context, id: u64, force: bool) {
        if !force && self.settings.confirm_close && self.busy_in(&[id]).is_some() {
            self.confirm = Some(Confirm::Pane(id));
            self.dont_ask = false;
            return;
        }
        let Some(ti) = self.tabs.iter().position(|t| t.root.contains(id)) else {
            self.panes.remove(&id);
            return;
        };
        if self.tabs[ti].root == Node::Leaf(id) {
            self.remove_tab(ctx, ti);
            return;
        }
        let t = &mut self.tabs[ti];
        t.root.remove(id);
        if t.focus == id {
            t.focus = t.root.leaves()[0];
        }
        self.panes.remove(&id);
    }

    fn close_tab(&mut self, ctx: &egui::Context, i: usize, force: bool) {
        let Some(t) = self.tabs.get(i) else { return };
        if !force && self.settings.confirm_close && self.busy_in(&t.root.leaves()).is_some() {
            self.confirm = Some(Confirm::Tab(t.id.clone()));
            self.dont_ask = false;
            return;
        }
        self.remove_tab(ctx, i);
    }

    /// Take a tab out (closed, or moved to another window): its sessions go with their Arcs.
    fn remove_tab(&mut self, ctx: &egui::Context, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(i);
        for id in t.root.leaves() {
            self.panes.remove(&id);
        }
        if self.tabs.is_empty() {
            self.closing = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.active > i || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.active = self.active.min(self.tabs.len() - 1);
    }

    fn copy_selection(&self, ctx: &egui::Context, clear: bool) -> bool {
        let Some(s) = self.focused_session() else {
            return false;
        };
        let mut t = s.term.lock();
        let text = t.selection_to_string().filter(|x| !x.is_empty());
        if let Some(text) = text {
            ctx.copy_text(text);
            if clear {
                t.selection = None;
            }
            return true;
        }
        false
    }

    /// Zoom of the tab shown; kept as the size of the tabs opened next.
    fn set_zoom(&mut self, ctx: &egui::Context, size: f32) {
        let size = size.clamp(6.0, 72.0);
        self.font_size = size;
        if let Some(t) = self.tabs.get_mut(self.active) {
            t.font_size = size;
        }
        ctx.request_repaint();
    }

    fn run(&mut self, ctx: &egui::Context, a: Act) {
        match a {
            Act::NewTab(p) => {
                let cwd = self.current_cwd();
                self.open_tab(ctx, p, cwd);
            }
            Act::NewWindow => {
                spawn_window(&[crate::NEW_WINDOW_ARG]);
            }
            Act::DuplicateTab => {
                let prof = self
                    .focused()
                    .and_then(|p| self.profile_index(&p.s.profile));
                let cwd = self.focused().and_then(|p| p.s.pty.cwd());
                self.open_tab(ctx, prof, cwd);
            }
            Act::ClosePane => {
                if let Some(t) = self.tabs.get(self.active) {
                    let f = t.focus;
                    self.close_pane(ctx, f, false);
                }
            }
            Act::CloseTab(i) => self.close_tab(ctx, i, false),
            Act::NextTab(d) => {
                let n = self.tabs.len() as i32;
                if n > 0 {
                    self.active = (self.active as i32 + d).rem_euclid(n) as usize;
                }
            }
            Act::GoTab(i) => {
                if i < self.tabs.len() {
                    self.active = i;
                }
            }
            Act::Split(sbs) => self.split(ctx, sbs),
            Act::Focus(d) => {
                if let Some(t) = self.tabs.get_mut(self.active) {
                    let mut rects = vec![];
                    t.root.rects(self.area, &mut rects);
                    if let Some(n) = layout::neighbor(&rects, t.focus, d) {
                        t.focus = n;
                    }
                }
            }
            Act::Resize(d) => {
                if let Some(t) = self.tabs.get_mut(self.active) {
                    let f = t.focus;
                    t.root.resize_toward(f, d, 0.05);
                }
            }
            Act::Copy => {
                self.copy_selection(ctx, false);
            }
            Act::Paste => {
                self.paste_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
            }
            Act::SelectAll => {
                if let Some(s) = self.focused_session() {
                    let mut t = s.term.lock();
                    let (top, bottom, last) = (
                        t.grid().topmost_line(),
                        t.grid().bottommost_line(),
                        t.grid().last_column(),
                    );
                    let mut sel = Selection::new(
                        SelectionType::Simple,
                        Point::new(top, Column(0)),
                        Side::Left,
                    );
                    sel.update(Point::new(bottom, last), Side::Right);
                    t.selection = Some(sel);
                }
            }
            Act::Find => {
                let fs = self.focused_session();
                let se = self.search.get_or_insert_with(Search::default);
                se.focus_box = true;
                // a selection on one line is a good start for the search
                if let Some(s) = fs {
                    if let Some(t) = s.term.lock().selection_to_string() {
                        if !t.is_empty() && !t.contains('\n') && t.len() < 200 {
                            se.query = t;
                        }
                    }
                }
            }
            Act::Zoom(d) => {
                let now = self
                    .tabs
                    .get(self.active)
                    .map_or(self.font_size, |t| t.font_size);
                self.set_zoom(ctx, now + d as f32)
            }
            Act::ZoomReset => self.set_zoom(ctx, self.settings.font_size),
            Act::Settings => self.settings_open = true,
            Act::About => self.about = true,
            Act::Fullscreen => {
                let f = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!f));
            }
            Act::Scroll(sc) => {
                if let Some(s) = self.focused_session() {
                    s.term.lock().scroll_display(sc);
                }
            }
            Act::Clear => {
                if let Some(s) = self.focused_session() {
                    {
                        let mut t = s.term.lock();
                        t.grid_mut().clear_history();
                        t.scroll_display(Scroll::Bottom);
                        t.selection = None;
                    }
                    // clear the screen too and let the shell draw a fresh prompt
                    s.write(b"\x0c".to_vec());
                }
            }
            Act::OpenLink(u) => open_link(&u),
            Act::CopyText(t) => ctx.copy_text(t),
            Act::OpenMenu => self.open_menu = true,
            Act::CloseTabActive => self.close_tab(ctx, self.active, false),
            Act::CloseWindow => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
        }
    }

    // ---- moving tabs between windows ------------------------------------------------------

    fn make_offer(&self, tab: &Tab) -> std::io::Result<Offer> {
        make_offer(&self.panes, tab)
    }

    fn receive(
        &mut self,
        ctx: &egui::Context,
        path: &std::path::Path,
        at: usize,
    ) -> std::io::Result<()> {
        let (st, fds) = handoff::take(path)?;
        let scheme = self.scheme(ctx);
        let opts = self.settings.session_options();
        let mut ids = vec![];
        for (p, fd) in st.panes.into_iter().zip(fds) {
            let s = Session::adopt(
                ctx,
                fd,
                p.pid,
                &p.profile,
                Size {
                    cols: p.cols.max(2),
                    rows: p.rows.max(1),
                },
                &opts,
                &scheme,
                p.replay.into_bytes(),
                p.title,
            )?;
            s.pty.nudge();
            ids.push(s.id);
            self.panes.insert(
                s.id,
                Pane {
                    s,
                    view: PaneView::default(),
                    exit_note: None,
                },
            );
        }
        if ids.is_empty() {
            return Err(std::io::Error::other("empty tab"));
        }
        let root = st
            .layout
            .renumber(&|i| ids.get(i as usize).copied().unwrap_or(ids[0]));
        let focus = ids.get(st.focus).copied().unwrap_or(ids[0]);
        let tid = format!("t{}", self.next_tab);
        self.next_tab += 1;
        let at = at.min(self.tabs.len());
        self.tabs.insert(
            at,
            Tab {
                id: tid,
                root,
                focus,
                font_size: self.font_size,
            },
        );
        self.active = at;
        Ok(())
    }

    fn tab_outcome(&mut self, ctx: &egui::Context, o: Outcome) {
        match o {
            Outcome::Received { at, payload } => {
                if let Err(e) = self.receive(ctx, std::path::Path::new(&payload), at) {
                    eprintln!("tab drop: {e}");
                }
            }
            Outcome::Reorder { id, to } => {
                if let Some((oid, off)) = self.offer.take() {
                    if oid == id {
                        off.cancel();
                    } else {
                        self.offer = Some((oid, off));
                    }
                }
                if let Some(from) = self.tabs.iter().position(|t| t.id == id) {
                    let to = w11ui::tabdrag::reorder_target(from, to, self.tabs.len());
                    let t = self.tabs.remove(from);
                    self.tabs.insert(to.min(self.tabs.len()), t);
                    self.active = to.min(self.tabs.len() - 1);
                }
            }
            Outcome::Gone { id } => {
                // the other window has the shells now (the offer hands them over)
                self.offer = None;
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.remove_tab(ctx, i);
                }
            }
            Outcome::Detach { id, payload } => {
                let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
                    return;
                };
                let path = match payload {
                    Some(p) => p,
                    None => match self.make_offer(&self.tabs[i]) {
                        Ok(o) => {
                            let p = o.path.to_string_lossy().into_owned();
                            self.offer = Some((id.clone(), o));
                            p
                        }
                        Err(e) => {
                            eprintln!("tear off: {e}");
                            return;
                        }
                    },
                };
                if self.tabs.len() < 2 {
                    // the only tab: nothing to tear off
                    if let Some((_, o)) = self.offer.take() {
                        o.cancel();
                    }
                    return;
                }
                if spawn_window(&[crate::TAKE_ARG, &path]) {
                    self.offer = None;
                    self.remove_tab(ctx, i);
                } else if let Some((_, o)) = self.offer.take() {
                    o.cancel();
                }
            }
        }
    }

    fn handle_dnd(&mut self, ctx: &egui::Context) {
        let events = match &mut self.dnd {
            Some(d) => {
                self.tabdrag.accept(ctx, d);
                d.poll()
            }
            None => vec![],
        };
        let mut dropped: Vec<PathBuf> = vec![];
        for ev in events {
            match self.tabdrag.event(ctx, ev) {
                Ok(Some(o)) => self.tab_outcome(ctx, o),
                Ok(None) => {}
                Err(DndEvent::Drop { paths, .. }) => dropped.extend(paths),
                Err(_) => {}
            }
        }
        let mut made = None;
        let (tabs, panes) = (&self.tabs, &self.panes);
        let out = {
            let mut f = |id: &str| -> Option<String> {
                let t = tabs.iter().find(|t| t.id == id)?;
                match make_offer(panes, t) {
                    Ok(o) => {
                        let p = o.path.to_string_lossy().into_owned();
                        made = Some((id.to_owned(), o));
                        Some(p)
                    }
                    Err(e) => {
                        eprintln!("tab drag: {e}");
                        None
                    }
                }
            };
            self.tabdrag.tick(ctx, self.dnd.as_mut(), &mut f)
        };
        if made.is_some() {
            self.offer = made;
        }
        if let Some(o) = out {
            self.tab_outcome(ctx, o);
        }
        // files dropped on the terminal: their paths, quoted, like other terminals
        dropped.extend(ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect::<Vec<_>>()
        }));
        if !dropped.is_empty() {
            if let Some(s) = self.focused_session() {
                let text: Vec<String> = dropped
                    .iter()
                    .map(|p| shell_quote(&p.to_string_lossy()))
                    .collect();
                let mode = *s.term.lock().mode();
                s.write(view::paste_bytes(&(text.join(" ") + " "), mode));
            }
        }
    }

    // ---- input ----------------------------------------------------------------------------

    fn shortcut(&self, key: Key, m: Modifiers, has_sel: bool) -> Option<Act> {
        let cs = m.ctrl && m.shift && !m.alt;
        let c = m.ctrl && !m.shift && !m.alt;
        let as_ = m.alt && m.shift && !m.ctrl;
        let a = m.alt && !m.shift && !m.ctrl;
        let digit = |k: Key| -> Option<usize> {
            use Key::*;
            [Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9]
                .iter()
                .position(|x| *x == k)
        };
        Some(match key {
            Key::T if cs => Act::NewTab(None),
            Key::N if cs => Act::NewWindow,
            Key::W if cs => Act::ClosePane,
            Key::D if cs => Act::DuplicateTab,
            Key::C if cs => Act::Copy,
            Key::V if cs => Act::Paste,
            Key::A if cs => Act::SelectAll,
            Key::F if cs => Act::Find,
            Key::Space if cs => Act::OpenMenu,
            Key::C if c && has_sel => Act::Copy,
            Key::Insert if c => Act::Copy,
            Key::Insert if m.shift && !m.ctrl && !m.alt => Act::Paste,
            Key::Tab if m.ctrl && !m.alt => Act::NextTab(if m.shift { -1 } else { 1 }),
            Key::PageUp if cs => Act::Scroll(Scroll::PageUp),
            Key::PageDown if cs => Act::Scroll(Scroll::PageDown),
            Key::PageUp if m.shift && !m.ctrl && !m.alt => Act::Scroll(Scroll::PageUp),
            Key::PageDown if m.shift && !m.ctrl && !m.alt => Act::Scroll(Scroll::PageDown),
            Key::ArrowUp if cs => Act::Scroll(Scroll::Delta(1)),
            Key::ArrowDown if cs => Act::Scroll(Scroll::Delta(-1)),
            Key::Home if cs => Act::Scroll(Scroll::Top),
            Key::End if cs => Act::Scroll(Scroll::Bottom),
            Key::Plus | Key::Equals if as_ => Act::Split(Some(true)),
            Key::Minus if as_ => Act::Split(Some(false)),
            Key::D if as_ => Act::Split(None),
            Key::ArrowLeft if a => Act::Focus(Dir::Left),
            Key::ArrowRight if a => Act::Focus(Dir::Right),
            Key::ArrowUp if a => Act::Focus(Dir::Up),
            Key::ArrowDown if a => Act::Focus(Dir::Down),
            Key::ArrowLeft if as_ => Act::Resize(Dir::Left),
            Key::ArrowRight if as_ => Act::Resize(Dir::Right),
            Key::ArrowUp if as_ => Act::Resize(Dir::Up),
            Key::ArrowDown if as_ => Act::Resize(Dir::Down),
            Key::Plus | Key::Equals if c => Act::Zoom(1),
            Key::Minus if c => Act::Zoom(-1),
            Key::Num0 if c => Act::ZoomReset,
            Key::Comma if c => Act::Settings,
            Key::F11 if !m.any() => Act::Fullscreen,
            k if cs && digit(k).is_some() => {
                let i = digit(k).unwrap();
                if i >= self.profiles.len() {
                    return None;
                }
                Act::NewTab(Some(i))
            }
            k if m.ctrl && m.alt && !m.shift && digit(k).is_some() => {
                let i = digit(k).unwrap();
                Act::GoTab(if i == 8 {
                    self.tabs.len().saturating_sub(1)
                } else {
                    i
                })
            }
            _ => return None,
        })
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let has_sel = self.focused_session().is_some_and(|s| {
            s.term
                .lock()
                .selection
                .as_ref()
                .is_some_and(|x| !x.is_empty())
        });
        let mut acts = vec![];
        let text_focus = self.text_focus;
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                if let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = e
                {
                    // in the search box, keep the editing keys for it
                    if text_focus
                        && !(modifiers.ctrl && modifiers.shift)
                        && !matches!(key, Key::Tab | Key::F11)
                    {
                        return true;
                    }
                    if let Some(a) = self.shortcut(*key, *modifiers, has_sel) {
                        acts.push(a);
                        return false;
                    }
                }
                true
            })
        });
        // Ctrl+C with a selection copies it and clears it (Windows Terminal); otherwise ^C
        for a in acts {
            if matches!(a, Act::Copy) && ctx.input(|i| i.modifiers.ctrl && !i.modifiers.shift) {
                self.copy_selection(ctx, true);
                continue;
            }
            self.pending.push(a);
        }
    }

    /// Keyboard input for the focused pane.
    fn pane_input(&mut self, ctx: &egui::Context) {
        let Some(t) = self.tabs.get(self.active) else {
            return;
        };
        let id = t.focus;
        let events = ctx.input(|i| i.events.clone());
        let mods = ctx.input(|i| i.modifiers);
        let mut close = false;
        let Some(p) = self.panes.get_mut(&id) else {
            return;
        };
        let s = p.s.clone();
        let mode = *s.term.lock().mode();
        let mut typed = false;
        let mut ime_edit = false;
        for ev in events {
            if p.exit_note.is_some() {
                if matches!(
                    ev,
                    Event::Key {
                        pressed: true,
                        key: Key::Enter | Key::Escape | Key::Space,
                        ..
                    }
                ) {
                    close = true;
                }
                continue;
            }
            match ev {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    if let Some(b) = view::key_bytes(key, modifiers, mode) {
                        s.write(b);
                        typed = true;
                    }
                }
                Event::Text(t) => {
                    if mods.ctrl && !mods.alt {
                        continue;
                    }
                    let mut b = vec![];
                    if mods.alt && !mods.ctrl {
                        b.push(0x1b);
                    }
                    b.extend_from_slice(t.as_bytes());
                    s.write(b);
                    typed = true;
                }
                Event::Paste(t) => {
                    s.write(view::paste_bytes(&t, mode));
                    typed = true;
                }
                Event::Ime(ime) => match ime {
                    egui::ImeEvent::Commit(t) => {
                        p.view.preedit.clear();
                        s.write(t.into_bytes());
                        typed = true;
                        ime_edit = true;
                    }
                    egui::ImeEvent::Preedit { text, .. } => p.view.preedit = text,
                    egui::ImeEvent::DeleteSurrounding { before_chars, .. } => {
                        s.write(vec![0x7f; before_chars]);
                        ime_edit = true;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        if typed {
            let mut t = s.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.selection = None;
            p.view.blink_epoch = Some(Instant::now());
        }
        if ime_edit {
            self.ime_hold = Some((Instant::now(), None));
        }
        if close {
            self.close_pane(ctx, id, true);
        }
    }

    // ---- frame parts ----------------------------------------------------------------------

    fn title_bar(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let titles: Vec<(String, String)> = self
            .tabs
            .iter()
            .map(|t| {
                let p = self.panes.get(&t.focus);
                let title = p
                    .and_then(|p| p.s.title())
                    .filter(|x| !x.trim().is_empty())
                    .unwrap_or_else(|| p.map_or_else(String::new, |p| p.s.profile.clone()));
                let n = t.root.leaves().len();
                let tip = if n > 1 {
                    format!("{title}\n{}", tr!("tab.panes", n = n))
                } else {
                    title.clone()
                };
                (title, tip)
            })
            .collect();
        let mut menu_act = None;
        let open_menu = std::mem::take(&mut self.open_menu);
        let strip = w11ui::chrome::title_bar(ui, "titlebar", |ui| {
            let tabs: Vec<w11ui::tabs::Tab<'_>> = titles
                .iter()
                .map(|(t, tip)| w11ui::tabs::Tab {
                    title: t,
                    tooltip: Some(tip),
                    icon: TabIcon::Line(Icon::Terminal, None),
                    modified: false,
                })
                .collect();
            let out = w11ui::tabs::tab_strip_ex(
                ui,
                &tabs,
                self.active,
                80.0 + 30.0,
                self.tabdrag.drop_x(),
            );
            // ▾ next to "+": the profile menu, like Windows Terminal
            let (full, resp) =
                ui.allocate_exact_size(vec2(26.0, w11ui::chrome::BAR_HEIGHT), Sense::click());
            let r = Rect::from_center_size(
                pos2(full.center().x - 4.0, full.center().y + 3.0),
                vec2(24.0, 28.0),
            );
            // grey while its menu is open, like every on-state
            let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&resp));
            if let Some(f) = w11ui::icons::subtle_fill(ui, &resp, open) {
                ui.painter().rect_filled(r, w11ui::tokens::RADIUS_MD, f);
            }
            w11ui::icons::paint(
                ui.painter(),
                Rect::from_center_size(r.center(), vec2(10.0, 10.0)),
                Icon::ChevronDown,
                ui.visuals().text_color(),
            );
            let resp = resp.on_hover_text(tr!("menu.profiles"));
            if open_menu {
                egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&resp));
            }
            egui::Popup::menu(&resp).show(|ui| {
                w11ui::ctxmenu::begin(ui);
                for (i, p) in self.profiles.iter().enumerate() {
                    let keys = if i < 9 {
                        format!("Ctrl+Shift+{}", i + 1)
                    } else {
                        String::new()
                    };
                    let label = if i == self.default_profile() {
                        format!("{}  ({})", p.name, tr!("menu.default"))
                    } else {
                        p.name.clone()
                    };
                    if w11ui::ctxmenu::item(ui, Some(Icon::Terminal), &label, &keys, true)
                        .on_hover_text(&p.program)
                        .clicked()
                    {
                        menu_act = Some(Act::NewTab(Some(i)));
                        ui.close();
                    }
                }
                w11ui::ctxmenu::separator(ui);
                if w11ui::ctxmenu::item(
                    ui,
                    Some(Icon::NewTab),
                    &tr!("menu.new_window"),
                    "Ctrl+Shift+N",
                    true,
                )
                .clicked()
                {
                    menu_act = Some(Act::NewWindow);
                    ui.close();
                }
                if w11ui::ctxmenu::item(
                    ui,
                    Some(Icon::Settings),
                    &tr!("menu.settings"),
                    "Ctrl+,",
                    true,
                )
                .clicked()
                {
                    menu_act = Some(Act::Settings);
                    ui.close();
                }
                if w11ui::ctxmenu::item(ui, Some(Icon::Info), &tr!("menu.about"), "", true)
                    .clicked()
                {
                    menu_act = Some(Act::About);
                    ui.close();
                }
            });
            out
        });
        self.tabdrag.after_strip(&ctx, &strip, self.dnd.is_some());
        if let Some(a) = menu_act {
            self.pending.push(a);
        }
        for ev in strip.events {
            match ev {
                TabEvent::Select(i) => self.active = i.min(self.tabs.len().saturating_sub(1)),
                TabEvent::Close(i) => self.pending.push(Act::CloseTab(i)),
                TabEvent::New => self.pending.push(Act::NewTab(None)),
                TabEvent::Move(from, to) => {
                    if from < self.tabs.len() && to < self.tabs.len() {
                        let t = self.tabs.remove(from);
                        self.tabs.insert(to, t);
                        self.active = to;
                    }
                }
                TabEvent::DragOut(i) => {
                    if let Some(id) = self.tabs.get(i).map(|t| t.id.clone()) {
                        if let Some(o) = self.tabdrag.begin(&ctx, self.dnd.as_ref(), id) {
                            self.tab_outcome(&ctx, o);
                        }
                    }
                }
            }
        }
    }

    fn terminal_area(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let opacity = self.opacity();
        let area = ui.max_rect();
        self.area = area;
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let m = self.metrics(&ctx);
        let scheme = self.scheme(&ctx);
        let mut rects = vec![];
        tab.root.rects(area, &mut rects);
        let focus = tab.focus;
        let multi = rects.len() > 1;
        let win_focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let mut acts = vec![];
        let mut new_focus = None;
        for (id, r) in &rects {
            let Some(p) = self.panes.get_mut(id) else {
                continue;
            };
            p.s.set_scheme(&scheme);
            let is_focus = *id == focus;
            let search = if is_focus { self.search.as_mut() } else { None };
            let out = view::show(
                ui,
                *r,
                &p.s,
                &mut p.view,
                is_focus && win_focused,
                &m,
                &scheme,
                search,
                self.settings.copy_on_select,
                opacity,
            );
            if out.clicked && !is_focus {
                new_focus = Some(*id);
            }
            if out.zoom != 0 {
                acts.push(Act::Zoom(out.zoom));
            }
            if let Some(t) = out.copy {
                acts.push(Act::CopyText(t));
            }
            if let Some(u) = out.open_link {
                acts.push(Act::OpenLink(u));
            }
            if let Some(a) = out.menu {
                if !is_focus {
                    new_focus = Some(*id);
                }
                acts.push(match a {
                    MenuAction::Copy => Act::Copy,
                    MenuAction::Paste => Act::Paste,
                    MenuAction::SelectAll => Act::SelectAll,
                    MenuAction::Find => Act::Find,
                    MenuAction::SplitRight => Act::Split(Some(true)),
                    MenuAction::SplitDown => Act::Split(Some(false)),
                    MenuAction::Clear => Act::Clear,
                    MenuAction::ClosePane => Act::ClosePane,
                    MenuAction::OpenLink(u) => Act::OpenLink(u),
                    MenuAction::CopyLink(u) => Act::CopyText(u),
                });
            }
            if let Some(code) = p.exit_note {
                let txt = tr!("pane.exited", code = code);
                use w11ui::tokens as tk;
                let c = tk::colors(ui.visuals());
                let g = ui.painter().layout_no_wrap(
                    txt,
                    egui::FontId::proportional(tk::TEXT_BODY),
                    c.text_primary,
                );
                // a note card 12 from the pane's corner, inset 12 × 8
                let br = Rect::from_min_size(
                    pos2(
                        r.min.x + tk::SPACE_12,
                        r.max.y - g.size().y - 2.0 * tk::SPACE_8 - tk::SPACE_12,
                    ),
                    g.size() + vec2(2.0 * tk::SPACE_12, 2.0 * tk::SPACE_8),
                );
                ui.painter()
                    .rect_filled(br, tk::RADIUS_LG, c.surface_window);
                ui.painter().rect_stroke(
                    br,
                    tk::RADIUS_LG,
                    Stroke::new(1.0, c.stroke_divider),
                    egui::StrokeKind::Inside,
                );
                ui.painter()
                    .galley(br.min + vec2(tk::SPACE_12, tk::SPACE_8), g, c.text_primary);
            }
        }
        // dividers (drag to resize) and the focus frame
        let mut divs = vec![];
        if let Some(tab) = self.tabs.get(self.active) {
            tab.root.dividers(area, &mut vec![], &mut divs);
        }
        let line = w11ui::tokens::colors(ui.visuals()).stroke_divider;
        for (k, d) in divs.iter().enumerate() {
            ui.painter()
                .rect_filled(d.rect, 0.0, w11ui::style::title_fill(ui.visuals()));
            let hit = d.rect.expand2(if d.side_by_side {
                vec2(3.0, 0.0)
            } else {
                vec2(0.0, 3.0)
            });
            let resp = ui.interact(
                hit,
                egui::Id::unique(("wt-div", k, d.path.clone())),
                Sense::drag(),
            );
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(if d.side_by_side {
                    egui::CursorIcon::ResizeHorizontal
                } else {
                    egui::CursorIcon::ResizeVertical
                });
                ui.painter().rect_filled(d.rect, 0.0, line);
            }
            if resp.dragged() {
                if let Some(p) = resp.interact_pointer_pos() {
                    let r = if d.side_by_side {
                        (p.x - d.area.min.x) / d.area.width()
                    } else {
                        (p.y - d.area.min.y) / d.area.height()
                    };
                    if let Some(t) = self.tabs.get_mut(self.active) {
                        t.root.set_ratio(&d.path, r);
                    }
                }
            }
        }
        if multi {
            if let Some((_, r)) = rects.iter().find(|(id, _)| *id == focus) {
                let accent = w11ui::tokens::colors(ui.visuals()).accent;
                ui.painter().rect_stroke(
                    *r,
                    0.0,
                    Stroke::new(1.0, accent),
                    egui::StrokeKind::Inside,
                );
            }
        }
        if let Some(n) = new_focus {
            if let Some(t) = self.tabs.get_mut(self.active) {
                t.focus = n;
            }
        }
        if let Some(r) = rects.iter().find(|(id, _)| *id == focus).map(|x| x.1) {
            self.search_box(ui, r);
        }
        self.pending.extend(acts);
    }

    fn search_box(&mut self, ui: &mut Ui, pane: Rect) {
        let Some(se) = self.search.as_mut() else {
            return;
        };
        let ctx = ui.ctx().clone();
        let mut close = false;
        let mut step: Option<bool> = None;
        let w = 340.0f32.min(pane.width() - 24.0);
        egui::Area::new(egui::Id::unique("wt-search"))
            .fixed_pos(pos2(pane.max.x - w - 22.0, pane.min.y + 8.0))
            .order(egui::Order::Foreground)
            .show(&ctx, |ui| {
                // a flyout: inset 6, the field and its buttons 2 apart
                egui::Frame::popup(ui.style())
                    .inner_margin(egui::Margin::same(w11ui::tokens::INSET_FLYOUT))
                    .show(ui, |ui| {
                        ui.set_width(w);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = w11ui::tokens::SPACE_2;
                            let before = se.query.clone();
                            let out = egui::TextEdit::singleline(&mut se.query)
                                .id(search_id())
                                .hint_text(tr!("find.hint"))
                                .desired_width(
                                    w - 4.0 * w11ui::tokens::ICON_BUTTON_W
                                        - 3.0 * w11ui::tokens::SPACE_2
                                        - w11ui::tokens::SPACE_8,
                                )
                                .show(ui);
                            w11ui::textinput::field(ui, &out, &se.query);
                            if std::mem::take(&mut se.focus_box) {
                                out.response.request_focus();
                            }
                            if out.response.has_focus() || out.response.lost_focus() {
                                let (enter, shift, esc) = ui.input(|i| {
                                    (
                                        i.key_pressed(Key::Enter),
                                        i.modifiers.shift,
                                        i.key_pressed(Key::Escape),
                                    )
                                });
                                if enter {
                                    step = Some(!shift);
                                    out.response.request_focus();
                                }
                                if esc {
                                    close = true;
                                }
                            }
                            if se.query != before {
                                step = Some(true);
                            }
                            ui.add_space(w11ui::tokens::SPACE_8 - w11ui::tokens::SPACE_2);
                            if text_toggle(ui, se.case, "Aa")
                                .on_hover_text(tr!("find.case"))
                                .clicked()
                            {
                                se.case = !se.case;
                                step = Some(true);
                            }
                            if chevron(ui, true).on_hover_text(tr!("find.prev")).clicked() {
                                step = Some(true);
                            }
                            if chevron(ui, false).on_hover_text(tr!("find.next")).clicked() {
                                step = Some(false);
                            }
                            if w11ui::icons::button(ui, Icon::Close, &tr!("find.close"), false)
                                .clicked()
                            {
                                close = true;
                            }
                        });
                        if se.not_found && !se.query.is_empty() {
                            ui.add_space(w11ui::tokens::SPACE_4);
                            ui.label(
                                egui::RichText::new(tr!("find.none"))
                                    .size(w11ui::tokens::TEXT_CAPTION)
                                    .color(w11ui::tokens::colors(ui.visuals()).text_secondary),
                            );
                        }
                    });
            });
        if let Some(up) = step {
            if let Some(s) = self.focused_session() {
                let se = self.search.as_mut().unwrap();
                let mut t = s.term.lock();
                if se.built_for != (se.query.clone(), se.case) {
                    se.rebuild();
                }
                se.step(&mut t, up);
            }
        }
        if close {
            self.search = None;
            ctx.memory_mut(|m| m.surrender_focus(search_id()));
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.about {
            let open = w11ui::chrome::dialog_window(
                ctx,
                "about",
                &tr!("about.title"),
                [420.0, 300.0],
                |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(10.0);
                        ui.add(
                            egui::Image::new(egui::include_image!("../assets/wterminal.svg"))
                                .fit_to_exact_size(vec2(72.0, 72.0)),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(tr!("app.name"))
                                .size(w11ui::tokens::TEXT_TITLE)
                                .strong(),
                        );
                        ui.label(tr!("about.version", v = env!("CARGO_PKG_VERSION")));
                        ui.add_space(6.0);
                        ui.label(tr!("about.desc"));
                        ui.add_space(6.0);
                        ui.hyperlink_to(
                            "github.com/xhkzeroone/wterminal",
                            env!("CARGO_PKG_REPOSITORY"),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new(tr!("about.license"))
                                .size(w11ui::tokens::TEXT_CAPTION)
                                .color(w11ui::tokens::colors(ui.visuals()).text_secondary),
                        );
                    });
                },
            );
            if !open {
                self.about = false;
            }
        }
        if self.settings_open {
            self.settings_dialog(ctx);
        }
        if let Some(c) = self.confirm.clone() {
            let (title, msg) = match &c {
                Confirm::Pane(id) => (tr!("confirm.pane_title"), self.busy_in(&[*id])),
                Confirm::Tab(id) => (
                    tr!("confirm.tab_title"),
                    self.tabs
                        .iter()
                        .find(|t| &t.id == id)
                        .and_then(|t| self.busy_in(&t.root.leaves())),
                ),
                Confirm::Window => (
                    tr!("confirm.window_title"),
                    self.busy_in(&self.panes.keys().copied().collect::<Vec<_>>()),
                ),
            };
            let what = msg.filter(|s| !s.is_empty()).map_or_else(
                || tr!("confirm.running"),
                |n| tr!("confirm.running_named", name = n),
            );
            let mut answer: Option<bool> = None;
            let mut dont = self.dont_ask;
            let open = w11ui::chrome::dialog_window(ctx, "confirm", &title, [440.0, 190.0], |ui| {
                use w11ui::tokens as tk;
                w11ui::chrome::dialog_body(
                    ui,
                    |ui| {
                        ui.label(egui::RichText::new(&title).size(tk::TEXT_SUBTITLE).strong());
                        ui.add_space(tk::SPACE_4);
                        ui.add(egui::Label::new(&what).wrap());
                        ui.add_space(tk::SPACE_12);
                        w11ui::check::checkbox(ui, &mut dont, tr!("confirm.dont_ask"));
                    },
                    // right to left: Cancel at the edge, the main button left of it
                    |ui| {
                        if ui
                            .add(w11ui::button::standard(tr!("confirm.cancel")).dialog())
                            .clicked()
                        {
                            answer = Some(false);
                        }
                        if ui
                            .add(w11ui::button::accent(tr!("confirm.close")).dialog())
                            .clicked()
                            || ui.input(|i| i.key_pressed(Key::Enter))
                        {
                            answer = Some(true);
                        }
                    },
                );
            });
            self.dont_ask = dont;
            if !open {
                answer = Some(false);
            }
            if let Some(yes) = answer {
                self.confirm = None;
                if yes {
                    if self.dont_ask {
                        self.settings.confirm_close = false;
                        self.save_settings();
                    }
                    match c {
                        Confirm::Pane(id) => self.close_pane(ctx, id, true),
                        Confirm::Tab(id) => {
                            if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                                self.close_tab(ctx, i, true);
                            }
                        }
                        Confirm::Window => {
                            self.closing = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                }
            }
        }
    }

    fn save_settings(&mut self) {
        self.settings.save();
        self.settings_stamp = Settings::stamp();
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        let fonts = self
            .mono_fonts
            .get_or_insert_with(settings::mono_families)
            .clone();
        let mut s = self.settings.clone();
        let profiles = self.profiles.clone();
        let open = w11ui::chrome::dialog_window(
            ctx,
            "settings",
            &tr!("settings.title"),
            [560.0, 520.0],
            |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    use w11ui::tokens as tk;
                    ui.spacing_mut().item_spacing.y = tk::SPACE_8;
                    // label column and control column 24 apart, rows 12 apart
                    egui::Grid::new("wt-settings")
                        .num_columns(2)
                        .spacing([tk::SPACE_24, tk::SPACE_12])
                        .show(ui, |ui| {
                            ui.label(tr!("settings.language"));
                            let cur = w11ui::i18n::LANGUAGES
                                .iter()
                                .find(|(c, _)| *c == s.language)
                                .map_or_else(|| tr!("settings.system"), |(_, n)| n.to_string());
                            egui::ComboBox::from_id_salt("lang")
                                .selected_text(cur)
                                .show_ui(ui, |ui| {
                                    w11ui::check::option_value(
                                        ui,
                                        &mut s.language,
                                        String::new(),
                                        tr!("settings.system"),
                                    );
                                    for (c, n) in w11ui::i18n::LANGUAGES {
                                        w11ui::check::option_value(
                                            ui,
                                            &mut s.language,
                                            c.to_string(),
                                            *n,
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(tr!("settings.default_profile"));
                            let cur = if s.default_profile.is_empty() {
                                format!("{} ($SHELL)", profiles[0].name)
                            } else {
                                s.default_profile.clone()
                            };
                            egui::ComboBox::from_id_salt("profile")
                                .selected_text(cur)
                                .show_ui(ui, |ui| {
                                    w11ui::check::option_value(
                                        ui,
                                        &mut s.default_profile,
                                        String::new(),
                                        format!("{} ($SHELL)", profiles[0].name),
                                    );
                                    for p in &profiles[1..] {
                                        w11ui::check::option_value(
                                            ui,
                                            &mut s.default_profile,
                                            p.name.clone(),
                                            &p.name,
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(tr!("settings.font"));
                            let cur = if s.font_family.is_empty() {
                                tr!("settings.system_mono")
                            } else {
                                s.font_family.clone()
                            };
                            egui::ComboBox::from_id_salt("font")
                                .selected_text(cur)
                                .height(320.0)
                                .show_ui(ui, |ui| {
                                    w11ui::check::option_value(
                                        ui,
                                        &mut s.font_family,
                                        String::new(),
                                        tr!("settings.system_mono"),
                                    );
                                    for f in &fonts {
                                        w11ui::check::option_value(
                                            ui,
                                            &mut s.font_family,
                                            f.clone(),
                                            f,
                                        );
                                    }
                                });
                            ui.end_row();

                            ui.label(tr!("settings.font_size"));
                            ui.add(
                                egui::DragValue::new(&mut s.font_size)
                                    .range(6.0..=48.0)
                                    .speed(0.25)
                                    .suffix(" px"),
                            );
                            ui.end_row();

                            ui.label(tr!("settings.scheme"));
                            ui.horizontal(|ui| {
                                use crate::colors::SchemeChoice::*;
                                ui.radio_value(&mut s.scheme, Auto, tr!("settings.scheme_auto"));
                                ui.radio_value(&mut s.scheme, Dark, tr!("settings.scheme_dark"));
                                ui.radio_value(&mut s.scheme, Light, tr!("settings.scheme_light"));
                                ui.radio_value(
                                    &mut s.scheme,
                                    Aubergine,
                                    tr!("settings.scheme_aubergine"),
                                );
                            });
                            ui.end_row();

                            ui.label(tr!("settings.cursor"));
                            ui.horizontal(|ui| {
                                ui.radio_value(
                                    &mut s.cursor,
                                    Cursor::Bar,
                                    tr!("settings.cursor_bar"),
                                );
                                ui.radio_value(
                                    &mut s.cursor,
                                    Cursor::Block,
                                    tr!("settings.cursor_block"),
                                );
                                ui.radio_value(
                                    &mut s.cursor,
                                    Cursor::Underline,
                                    tr!("settings.cursor_underline"),
                                );
                            });
                            ui.end_row();

                            ui.label("");
                            w11ui::check::checkbox(
                                ui,
                                &mut s.cursor_blink,
                                tr!("settings.cursor_blink"),
                            );
                            ui.end_row();

                            ui.label(tr!("settings.opacity"));
                            ui.add(egui::Slider::new(&mut s.opacity, 10..=100).suffix(" %"));
                            ui.end_row();

                            ui.label(tr!("settings.scrollback"));
                            ui.add(
                                egui::DragValue::new(&mut s.scrollback)
                                    .range(0..=1_000_000)
                                    .speed(100.0),
                            );
                            ui.end_row();
                        });
                    ui.add_space(tk::SPACE_16);
                    // background and text over the scheme: ready-made themes or free colors
                    ui.label(tr!("settings.colors"));
                    ui.add_space(tk::SPACE_4);
                    let base = s.scheme.scheme(ui.visuals().dark_mode);
                    w11ui::colortheme::picker(ui, &mut s.bg, &mut s.fg, base.bg, base.fg);
                    ui.add_space(tk::SPACE_8);
                    ui.separator();
                    ui.add_space(tk::SPACE_8);
                    w11ui::check::checkbox(
                        ui,
                        &mut s.copy_on_select,
                        tr!("settings.copy_on_select"),
                    );
                    w11ui::check::checkbox(ui, &mut s.inherit_cwd, tr!("settings.inherit_cwd"));
                    w11ui::check::checkbox(ui, &mut s.confirm_close, tr!("settings.confirm_close"));
                    ui.add_space(tk::SPACE_16);
                    ui.label(
                        egui::RichText::new(tr!(
                            "settings.file",
                            path = w11ui::xdg::config_home()
                                .join("wterminal/settings.json")
                                .display()
                                .to_string()
                        ))
                        .size(w11ui::tokens::TEXT_CAPTION)
                        .color(w11ui::tokens::colors(ui.visuals()).text_secondary),
                    );
                });
            },
        );
        if s != self.settings {
            self.apply_settings(ctx, s);
            self.save_settings();
        }
        if !open {
            self.settings_open = false;
        }
    }

    fn apply_settings(&mut self, ctx: &egui::Context, s: Settings) {
        let old = std::mem::replace(&mut self.settings, s);
        if old.language != self.settings.language {
            settings::init_language(&self.settings);
        }
        // the font size of Settings is the app's: every tab takes it
        if old.font_size != self.settings.font_size {
            self.font_size = self.settings.font_size;
            for t in &mut self.tabs {
                t.font_size = self.settings.font_size;
            }
        }
        if old.scheme != self.settings.scheme
            || old.bg != self.settings.bg
            || old.fg != self.settings.fg
        {
            self.apply_scheme_to_style(ctx);
        }
        if old.scrollback != self.settings.scrollback
            || old.cursor != self.settings.cursor
            || old.cursor_blink != self.settings.cursor_blink
        {
            let o = self.settings.session_options();
            for p in self.panes.values() {
                p.s.set_options(&o);
            }
        }
        ctx.request_repaint();
    }

    fn load_fonts(&mut self, ctx: &egui::Context) {
        let fam = self.settings.font_family.clone();
        if self.fonts_for.as_ref() == Some(&fam) {
            return;
        }
        let base = ctx.fonts(|f| f.definitions().clone());
        let (defs, faces) = fonts::build(&base, &fam);
        ctx.set_fonts(defs);
        self.faces = faces;
        self.fonts_for = Some(fam);
    }

    /// Shells that exited: close their panes (or show the exit code).
    fn reap(&mut self, ctx: &egui::Context) {
        crate::pty::reap_orphans();
        let mut gone = vec![];
        for (id, p) in &mut self.panes {
            if p.exit_note.is_some() {
                continue;
            }
            if let Some(code) = p.s.exit_code() {
                // 0, or hung up / killed by a signal: close like Windows Terminal ("graceful")
                if code == 0 || code == 129 || code == 130 || code == 143 {
                    gone.push(*id);
                } else {
                    p.exit_note = Some(code);
                }
            }
            for t in p.s.shared.clipboard.lock().unwrap().drain(..) {
                ctx.copy_text(t);
            }
        }
        for id in gone {
            self.close_pane(ctx, id, true);
        }
    }

    fn reload_settings_if_changed(&mut self, ctx: &egui::Context) {
        if self.settings_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.settings_checked = Instant::now();
        let st = Settings::stamp();
        if st != self.settings_stamp {
            self.settings_stamp = st;
            let s = Settings::load();
            if s != self.settings {
                self.apply_settings(ctx, s);
            }
        }
        // the font family may change in another window too
        self.load_fonts(ctx);
    }

    fn focus_reports(&mut self, ctx: &egui::Context) {
        let wf = ctx.input(|i| i.viewport().focused.unwrap_or(true));
        let fp = self.tabs.get(self.active).map(|t| t.focus);
        let now = if wf { fp } else { None };
        if now != self.focused_pane {
            for (id, seq) in [(self.focused_pane, b"\x1b[O"), (now, b"\x1b[I")] {
                if let Some(p) = id.and_then(|id| self.panes.get(&id)) {
                    if p.s
                        .term
                        .lock()
                        .mode()
                        .contains(alacritty_terminal::term::TermMode::FOCUS_IN_OUT)
                    {
                        p.s.write(seq.to_vec());
                    }
                }
            }
            self.focused_pane = now;
        }
        self.win_focused = wf;
    }
}

impl App {
    /// Menus for the Plasma Global Menu (the window itself has none, like Windows Terminal).
    fn global_menu(&self) -> Vec<MenuItem<Act>> {
        let it = |label: String, a: Act, keys: &[&str], icon: &str| {
            let mut m = MenuItem::action(label, a);
            if !keys.is_empty() {
                m = m.shortcut(keys);
            }
            if !icon.is_empty() {
                m = m.icon(icon);
            }
            m
        };
        let has_sel = self.focused_session().is_some_and(|s| {
            s.term
                .lock()
                .selection
                .as_ref()
                .is_some_and(|x| !x.is_empty())
        });
        let multi = self
            .tabs
            .get(self.active)
            .is_some_and(|t| t.root.leaves().len() > 1);
        let digits = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
        let profiles: Vec<MenuItem<Act>> = self
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let keys: Vec<&str> = if i < 9 {
                    vec!["Control", "Shift", digits[i]]
                } else {
                    vec![]
                };
                it(
                    p.name.clone(),
                    Act::NewTab(Some(i)),
                    &keys,
                    "utilities-terminal",
                )
            })
            .collect();
        vec![
            MenuItem::submenu(
                tr!("gmenu.file"),
                vec![
                    it(
                        tr!("gmenu.new_tab"),
                        Act::NewTab(None),
                        &["Control", "Shift", "t"],
                        "tab-new",
                    ),
                    MenuItem::submenu(tr!("gmenu.new_tab_profile"), profiles),
                    it(
                        tr!("menu.new_window"),
                        Act::NewWindow,
                        &["Control", "Shift", "n"],
                        "window-new",
                    ),
                    it(
                        tr!("gmenu.duplicate_tab"),
                        Act::DuplicateTab,
                        &["Control", "Shift", "d"],
                        "tab-duplicate",
                    ),
                    MenuItem::separator(),
                    it(
                        tr!("menu.split_right"),
                        Act::Split(Some(true)),
                        &["Alt", "Shift", "plus"],
                        "view-split-left-right",
                    ),
                    it(
                        tr!("menu.split_down"),
                        Act::Split(Some(false)),
                        &["Alt", "Shift", "minus"],
                        "view-split-top-bottom",
                    ),
                    MenuItem::separator(),
                    it(
                        tr!("menu.close_pane"),
                        Act::ClosePane,
                        if multi {
                            &["Control", "Shift", "w"]
                        } else {
                            &[]
                        },
                        "view-close",
                    )
                    .enabled(multi),
                    it(
                        tr!("gmenu.close_tab"),
                        Act::CloseTabActive,
                        if multi {
                            &[]
                        } else {
                            &["Control", "Shift", "w"]
                        },
                        "tab-close",
                    ),
                    it(
                        tr!("gmenu.close_window"),
                        Act::CloseWindow,
                        &["Alt", "F4"],
                        "window-close",
                    ),
                ],
            ),
            MenuItem::submenu(
                tr!("gmenu.edit"),
                vec![
                    it(
                        tr!("menu.copy"),
                        Act::Copy,
                        &["Control", "Shift", "c"],
                        "edit-copy",
                    )
                    .enabled(has_sel),
                    it(
                        tr!("menu.paste"),
                        Act::Paste,
                        &["Control", "Shift", "v"],
                        "edit-paste",
                    ),
                    it(
                        tr!("menu.select_all"),
                        Act::SelectAll,
                        &["Control", "Shift", "a"],
                        "edit-select-all",
                    ),
                    MenuItem::separator(),
                    it(
                        tr!("menu.find"),
                        Act::Find,
                        &["Control", "Shift", "f"],
                        "edit-find",
                    ),
                    it(tr!("menu.clear"), Act::Clear, &[], "edit-clear-history"),
                    MenuItem::separator(),
                    it(
                        tr!("menu.settings"),
                        Act::Settings,
                        &["Control", "comma"],
                        "configure",
                    ),
                ],
            ),
            MenuItem::submenu(
                tr!("gmenu.view"),
                vec![
                    it(
                        tr!("gmenu.zoom_in"),
                        Act::Zoom(1),
                        &["Control", "equal"],
                        "zoom-in",
                    ),
                    it(
                        tr!("gmenu.zoom_out"),
                        Act::Zoom(-1),
                        &["Control", "minus"],
                        "zoom-out",
                    ),
                    it(
                        tr!("gmenu.zoom_reset"),
                        Act::ZoomReset,
                        &["Control", "0"],
                        "zoom-original",
                    ),
                    MenuItem::separator(),
                    it(
                        tr!("gmenu.next_tab"),
                        Act::NextTab(1),
                        &["Control", "Tab"],
                        "go-next",
                    ),
                    it(
                        tr!("gmenu.prev_tab"),
                        Act::NextTab(-1),
                        &["Control", "Shift", "Tab"],
                        "go-previous",
                    ),
                    MenuItem::separator(),
                    it(
                        tr!("gmenu.fullscreen"),
                        Act::Fullscreen,
                        &["F11"],
                        "view-fullscreen",
                    ),
                ],
            ),
            MenuItem::submenu(
                tr!("gmenu.help"),
                vec![it(tr!("about.title"), Act::About, &[], "help-about")],
            ),
        ]
    }
}

fn make_offer(panes: &HashMap<u64, Pane>, tab: &Tab) -> std::io::Result<Offer> {
    let leaves = tab.root.leaves();
    let sessions: Vec<Arc<Session>> = leaves
        .iter()
        .filter_map(|id| panes.get(id).map(|p| p.s.clone()))
        .collect();
    if sessions.len() != leaves.len() {
        return Err(std::io::Error::other("pane missing"));
    }
    let layout = tab
        .root
        .renumber(&|id| leaves.iter().position(|x| *x == id).unwrap_or(0) as u64);
    let focus = leaves.iter().position(|x| *x == tab.focus).unwrap_or(0);
    handoff::offer(layout, focus, sessions)
}

/// Previous / next match: an icon button 32 × 30 (Subtle ground, radius 6, focus ring).
fn chevron(ui: &mut Ui, up: bool) -> egui::Response {
    use w11ui::tokens as tk;
    let (r, resp) = ui.allocate_exact_size(vec2(tk::ICON_BUTTON_W, tk::CONTROL_H), Sense::click());
    if let Some(f) = w11ui::icons::subtle_fill(ui, &resp, false) {
        ui.painter().rect_filled(r, tk::RADIUS_MD, f);
    }
    if resp.has_focus() {
        tk::paint_focus(ui, r, tk::RADIUS_MD);
    }
    let c = r.center();
    let col = tk::colors(ui.visuals()).text_primary;
    let d = if up { -1.0 } else { 1.0 };
    ui.painter().line(
        vec![
            pos2(c.x - 5.0, c.y - 2.5 * d),
            pos2(c.x, c.y + 2.5 * d),
            pos2(c.x + 5.0, c.y - 2.5 * d),
        ],
        Stroke::new(tk::icon_stroke(16.0), col),
    );
    resp
}

/// A text toggle the size of an icon button ("Aa": match case): grey when on.
fn text_toggle(ui: &mut Ui, on: bool, text: &str) -> egui::Response {
    use w11ui::tokens as tk;
    let (r, resp) = ui.allocate_exact_size(vec2(tk::ICON_BUTTON_W, tk::CONTROL_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), on, text));
    if let Some(f) = w11ui::icons::subtle_fill(ui, &resp, on) {
        ui.painter().rect_filled(r, tk::RADIUS_MD, f);
    }
    if resp.has_focus() {
        tk::paint_focus(ui, r, tk::RADIUS_MD);
    }
    let c = tk::colors(ui.visuals());
    ui.painter().text(
        r.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(tk::TEXT_BODY),
        if on { c.text_strong } else { c.text_primary },
    );
    resp
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@%".contains(c))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn open_link(u: &str) {
    use std::os::unix::process::CommandExt;
    let _ = std::process::Command::new("xdg-open")
        .arg(u)
        .process_group(0)
        .spawn();
}

/// Start another wterminal window (process).
fn spawn_window(args: &[&str]) -> bool {
    use std::os::unix::process::CommandExt;
    match std::env::current_exe() {
        Ok(exe) => std::process::Command::new(exe)
            .args(args)
            .process_group(0)
            .spawn()
            .is_ok(),
        Err(_) => false,
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // the window is transparent: only what is painted shows
        [0.0; 4]
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(d) = &mut self.dnd {
            d.fix_input(raw);
        }
        if let Some(t) = &mut self.ti {
            t.inject(raw);
        }
        // egui turns Ctrl+C / Ctrl+X / Ctrl+V into clipboard events; in a terminal they are
        // ^C, ^X, ^V (copy and paste are Ctrl+Shift+C / Ctrl+Shift+V)
        if !self.text_focus {
            for e in raw.events.iter_mut() {
                let key = match e {
                    Event::Copy => Key::C,
                    Event::Cut => Key::X,
                    Event::Paste(_) if !self.paste_requested => Key::V,
                    Event::Paste(_) => {
                        self.paste_requested = false;
                        continue;
                    }
                    _ => continue,
                };
                *e = Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers {
                        ctrl: true,
                        command: true,
                        ..Default::default()
                    },
                };
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.first_frame {
            self.first_frame = false;
            match Dnd::new(frame, &ctx) {
                Ok(d) => self.dnd = Some(d),
                Err(e) => eprintln!("{e}"),
            }
            match TextInput::new(frame, &ctx) {
                Ok(t) => self.ti = Some(t),
                Err(e) => eprintln!("{e} (using winit's input method support)"),
            }
            self.load_fonts(&ctx);
        }
        if let Some(m) = &mut self.menu {
            m.attach(frame);
            self.pending.extend(m.poll());
        }
        w11ui::sysconf::poll(&ctx);

        // tabs asked for by a later `wterminal …`: open here, raise the window
        let mut asked = vec![];
        if let Some(inst) = &mut self.instance {
            inst.set_focused(ctx.input(|i| i.focused));
            asked = inst.poll();
        }
        if !asked.is_empty() {
            for a in &asked {
                self.launch(&ctx, crate::Launch::decode(a));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
        self.reload_settings_if_changed(&ctx);
        self.reap(&ctx);

        // closing the window
        if ctx.input(|i| i.viewport().close_requested()) {
            if handoff::pending() && self.waiting_handoff.is_none() {
                // a tab is on its way to another window: stay (hidden) until it got there
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.waiting_handoff = Some(Instant::now());
            } else if !self.closing
                && self.settings.confirm_close
                && self
                    .busy_in(&self.panes.keys().copied().collect::<Vec<_>>())
                    .is_some()
            {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm = Some(Confirm::Window);
                self.dont_ask = false;
            }
        }
        if let Some(t) = self.waiting_handoff {
            if !handoff::pending() || t.elapsed() > Duration::from_secs(20) {
                self.waiting_handoff = None;
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
        }
        if crate::pty::has_orphans() {
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        self.handle_dnd(&ctx);
        if self.confirm.is_none() {
            self.shortcuts(&ctx);
        }
        for a in std::mem::take(&mut self.pending) {
            self.run(&ctx, a);
        }
        if self.tabs.is_empty() {
            return;
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.focus_reports(&ctx);

        self.title_bar(ui);
        // the Plasma Global Menu shows File / Edit / View / Help: otherwise a menu bar here
        if !self.menu.as_ref().is_some_and(|m| m.is_shown()) {
            let items = self.global_menu();
            self.menu_bar(ui, &items);
        }
        let bg = self.scheme(&ctx).bg.gamma_multiply(self.opacity());
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg))
            .show(ui, |ui| self.terminal_area(ui));

        // keyboard goes to the focused pane unless the search box has it
        self.text_focus = ctx.memory(|m| m.focused()) == Some(search_id());
        let menu_open = egui::Popup::is_any_open(&ctx);
        if !self.text_focus && self.confirm.is_none() && !menu_open {
            self.pane_input(&ctx);
        }
        self.dialogs(&ctx);
        for a in std::mem::take(&mut self.pending) {
            self.run(&ctx, a);
        }

        // input method: at the cursor of the focused pane (or the search box)
        let ime_rect = self.focused().and_then(|p| p.view.cursor_rect);
        // sudo, ssh, passwd… reading a password: the input method is told so
        let purpose = if self.focused().is_some_and(|p| p.s.password_input()) {
            egui::IMEPurpose::Password
        } else {
            egui::IMEPurpose::Terminal
        };
        let mut around = if self.text_focus {
            None
        } else {
            self.focused()
                .and_then(|p| view::surrounding(&p.s.term.lock()))
        };
        if let Some((since, held)) = &mut self.ime_hold {
            let now = around.as_ref().map(|a| a.text.clone());
            let held = held.get_or_insert_with(|| now.clone().unwrap_or_default());
            if since.elapsed() < Duration::from_millis(150)
                && now.as_deref().unwrap_or("") == held.as_str()
            {
                around = None;
                ctx.request_repaint_after(Duration::from_millis(10));
            } else {
                self.ime_hold = None;
            }
        }
        if let Some(t) = &mut self.ti {
            if self.text_focus {
                t.update(&ctx, w11ui::textinput::take_field(&ctx), false);
            } else {
                if let Some(r) = ime_rect {
                    if self.win_focused && self.confirm.is_none() {
                        ctx.output_mut(|o| {
                            o.ime = Some(egui::output::IMEOutput {
                                purpose,
                                rect: self.area,
                                cursor_rect: r,
                                should_interrupt_composition: false,
                            })
                        });
                    }
                }
                t.update(&ctx, around, false);
            }
        } else if !self.text_focus {
            if let Some(r) = ime_rect {
                ctx.output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput {
                        purpose,
                        rect: self.area,
                        cursor_rect: r,
                        should_interrupt_composition: false,
                    })
                });
            }
        }

        if self.menu.is_some() {
            let items = self.global_menu();
            if let Some(m) = &mut self.menu {
                m.set(items);
            }
        }
        w11ui::chrome::window_frame(ui);
        let title = self
            .focused()
            .map(|p| {
                p.s.title()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| p.s.profile.clone())
            })
            .unwrap_or_default();
        let title = if title.is_empty() {
            tr!("app.name")
        } else {
            tr!("app.title", name = title)
        };
        if title != self.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.last_title = title;
        }
        if !self.pending.is_empty() {
            ctx.request_repaint();
        }
    }
}

fn menu_entries(ui: &mut Ui, items: &[MenuItem<Act>], out: &mut Vec<Act>) {
    use w11ui::ctxmenu;
    for m in items {
        if m.separator {
            ctxmenu::separator(ui);
        } else if !m.children.is_empty() {
            ctxmenu::submenu(ui, None, &m.label.replace('_', ""), |ui| {
                menu_entries(ui, &m.children, out)
            });
        } else if let Some(a) = &m.action {
            let check = matches!(
                m.toggle,
                Some(w11ui::dbusmenu::Toggle::Check(true) | w11ui::dbusmenu::Toggle::Radio(true))
            );
            let keys = m.shortcut.as_deref().map(keys_text).unwrap_or_default();
            let icon = if check {
                Some(Icon::Check)
            } else {
                act_icon(a)
            };
            if ctxmenu::item(ui, icon, &m.label.replace('_', ""), &keys, m.enabled).clicked() {
                out.push(a.clone());
                ui.close();
            }
        }
    }
}

/// The icon of a menu bar item: the one the same command has in the right-click and ▾ menus.
fn act_icon(a: &Act) -> Option<Icon> {
    Some(match a {
        Act::NewTab(_) => Icon::Terminal,
        Act::NewWindow => Icon::NewTab,
        Act::Split(Some(false)) => Icon::SplitDown,
        Act::Split(_) => Icon::SplitRight,
        Act::ClosePane | Act::CloseTab(_) | Act::CloseTabActive => Icon::Close,
        Act::Copy => Icon::Copy,
        Act::Paste => Icon::Paste,
        Act::Find => Icon::Search,
        Act::Clear => Icon::Delete,
        Act::Settings => Icon::Settings,
        Act::About => Icon::Info,
        _ => return None,
    })
}

/// dbusmenu shortcut (`["Control", "Shift", "t"]`) as shown in a menu: `Ctrl+Shift+T`.
fn keys_text(keys: &[String]) -> String {
    keys.iter()
        .map(|k| match k.as_str() {
            "Control" => "Ctrl".to_owned(),
            "Super" => "Meta".to_owned(),
            "plus" => "Plus".to_owned(),
            "minus" => "Minus".to_owned(),
            "equal" => "=".to_owned(),
            "comma" => ",".to_owned(),
            k if k.chars().count() == 1 => k.to_uppercase(),
            k => k.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("+")
}
