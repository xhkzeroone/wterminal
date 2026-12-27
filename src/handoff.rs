//! Moving a tab to another wterminal window (another process) with its shells still running.
//!
//! The window the tab leaves offers it on a Unix socket in `$XDG_RUNTIME_DIR/wterminal/`; the
//! socket path is the drag payload (`w11ui::tabdrag`) or the `--take` argument of a new window.
//! When the other window connects, every pane stops reading its PTY, its screen, scrollback and
//! modes are written out as an escape-sequence stream, and the PTY master descriptors travel
//! over the socket (SCM_RIGHTS). The shell never notices.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use alacritty_terminal::grid::{Dimensions, Grid};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor};
use serde::{Deserialize, Serialize};

use crate::layout::Node;
use crate::session::{Proxy, Session};

#[derive(Serialize, Deserialize, Debug)]
pub struct PaneState {
    pub pid: i32,
    pub profile: String,
    pub title: Option<String>,
    pub cols: usize,
    pub rows: usize,
    pub replay: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct TabState {
    /// Layout with leaves numbered by their index in `panes`.
    pub layout: Node,
    pub focus: usize,
    pub panes: Vec<PaneState>,
}

static PENDING: AtomicUsize = AtomicUsize::new(0);

/// Offers still waiting for (or busy with) the other window: the process must not exit yet.
pub fn pending() -> bool {
    PENDING.load(Ordering::Relaxed) > 0
}

pub struct Offer {
    pub path: PathBuf,
    cancel: Arc<AtomicBool>,
}

impl Offer {
    /// The tab stays here after all (dropped back on its own tab strip).
    pub fn cancel(self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn runtime_dir() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("wterminal")
}

/// Offer the panes of a tab. `layout` numbers the panes by their index in `panes`.
pub fn offer(layout: Node, focus: usize, panes: Vec<Arc<Session>>) -> io::Result<Offer> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = runtime_dir();
    std::fs::create_dir_all(&dir)?;
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let path = dir.join(format!(
        "{}-{}.sock",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let cancel = Arc::new(AtomicBool::new(false));
    PENDING.fetch_add(1, Ordering::Relaxed);
    let (c, p) = (cancel.clone(), path.clone());
    std::thread::Builder::new()
        .name("wterminal-handoff".into())
        .spawn(move || {
            let start = Instant::now();
            loop {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Err(e) = send(stream, &layout, focus, &panes) {
                            eprintln!("tab hand-over: {e}");
                        }
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if c.load(Ordering::Relaxed) || start.elapsed() > Duration::from_secs(60) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                    Err(e) => {
                        eprintln!("tab hand-over: {e}");
                        break;
                    }
                }
            }
            let _ = std::fs::remove_file(&p);
            drop(panes);
            PENDING.fetch_sub(1, Ordering::Relaxed);
        })?;
    Ok(Offer { path, cancel })
}

fn send(stream: UnixStream, layout: &Node, focus: usize, panes: &[Arc<Session>]) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    let mut states = vec![];
    for s in panes {
        s.freeze();
        let mut t = s.term.lock();
        let replay = dump(&mut t);
        let size = s.size();
        states.push(PaneState {
            pid: s.pty.pid,
            profile: s.profile.clone(),
            title: s.title(),
            cols: size.cols,
            rows: size.rows,
            replay,
        });
    }
    let json = serde_json::to_vec(&TabState {
        layout: layout.clone(),
        focus,
        panes: states,
    })
    .map_err(io::Error::other)?;
    let fds: Vec<RawFd> = panes.iter().map(|s| s.pty.fd()).collect();
    send_fds(&stream, &(json.len() as u64).to_le_bytes(), &fds)?;
    (&stream).write_all(&json)?;
    // wait until the other side has read everything (it closes the socket)
    let mut b = [0u8; 1];
    let _ = (&stream).read(&mut b);
    Ok(())
}

/// Take the tab offered at `path`.
pub fn take(path: &Path) -> io::Result<(TabState, Vec<OwnedFd>)> {
    let stream = UnixStream::connect(path)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut len = [0u8; 8];
    let fds = recv_fds(&stream, &mut len)?;
    let mut json = vec![0u8; u64::from_le_bytes(len) as usize];
    (&stream).read_exact(&mut json)?;
    let st: TabState = serde_json::from_slice(&json).map_err(io::Error::other)?;
    if st.panes.len() != fds.len() {
        return Err(io::Error::other("hand-over: descriptor count mismatch"));
    }
    Ok((st, fds))
}

fn send_fds(s: &UnixStream, data: &[u8], fds: &[RawFd]) -> io::Result<()> {
    unsafe {
        let space = libc::CMSG_SPACE((fds.len() * std::mem::size_of::<RawFd>()) as u32) as usize;
        let mut cbuf = vec![0u8; space];
        let mut iov = libc::iovec {
            iov_base: data.as_ptr() as *mut _,
            iov_len: data.len(),
        };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let c = libc::CMSG_FIRSTHDR(&msg);
        (*c).cmsg_level = libc::SOL_SOCKET;
        (*c).cmsg_type = libc::SCM_RIGHTS;
        (*c).cmsg_len = libc::CMSG_LEN((fds.len() * std::mem::size_of::<RawFd>()) as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast::<RawFd>(), fds.len());
        if libc::sendmsg(s.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn recv_fds(s: &UnixStream, data: &mut [u8]) -> io::Result<Vec<OwnedFd>> {
    const MAX: usize = 64;
    let mut out = vec![];
    unsafe {
        let space = libc::CMSG_SPACE((MAX * std::mem::size_of::<RawFd>()) as u32) as usize;
        let mut cbuf = vec![0u8; space];
        let mut iov = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        let n = libc::recvmsg(
            s.as_raw_fd(),
            &mut msg,
            libc::MSG_CMSG_CLOEXEC | libc::MSG_WAITALL,
        );
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        if (n as usize) < data.len() {
            return Err(io::Error::other("hand-over: short message"));
        }
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let bytes = (*c).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let p = libc::CMSG_DATA(c).cast::<RawFd>();
                for i in 0..bytes / std::mem::size_of::<RawFd>() {
                    out.push(OwnedFd::from_raw_fd(*p.add(i)));
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Terminal contents as an escape-sequence stream

fn sgr_color(out: &mut String, c: Color, fg: bool) {
    use std::fmt::Write;
    let base = if fg { 30 } else { 40 };
    match c {
        Color::Named(n) => {
            let i = n as usize;
            if i < 8 {
                let _ = write!(out, ";{}", base + i);
            } else if i < 16 {
                let _ = write!(out, ";{}", base + 60 + i - 8);
            } else if n == NamedColor::Foreground || n == NamedColor::Background {
                let _ = write!(out, ";{}", base + 9);
            } else {
                let _ = write!(out, ";{}", base + 9);
            }
        }
        Color::Indexed(i) => {
            let _ = write!(out, ";{};5;{i}", base + 8);
        }
        Color::Spec(rgb) => {
            let _ = write!(out, ";{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b);
        }
    }
}

fn sgr(out: &mut String, cell: &Cell) {
    out.push_str("\x1b[0");
    let f = cell.flags;
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
    ] {
        if f.contains(flag) {
            out.push(';');
            out.push_str(code);
        }
    }
    if f.contains(Flags::DOUBLE_UNDERLINE) {
        out.push_str(";21");
    } else if f.contains(Flags::UNDERCURL) {
        out.push_str(";4:3");
    } else if f.contains(Flags::DOTTED_UNDERLINE) {
        out.push_str(";4:4");
    } else if f.contains(Flags::DASHED_UNDERLINE) {
        out.push_str(";4:5");
    } else if f.contains(Flags::UNDERLINE) {
        out.push_str(";4");
    }
    sgr_color(out, cell.fg, true);
    sgr_color(out, cell.bg, false);
    out.push('m');
}

type Pen = (Color, Color, Flags);

fn pen(c: &Cell) -> Pen {
    (
        c.fg,
        c.bg,
        c.flags
            & !(Flags::WRAPLINE
                | Flags::WIDE_CHAR
                | Flags::WIDE_CHAR_SPACER
                | Flags::LEADING_WIDE_CHAR_SPACER),
    )
}

/// One row; `trim` drops trailing blank cells. Returns whether the row wraps into the next one.
fn row(out: &mut String, grid: &Grid<Cell>, line: Line, trim: bool, cur: &mut Option<Pen>) -> bool {
    let cols = grid.columns();
    let r = &grid[line];
    let wraps = r[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
    let mut end = cols;
    if trim && !wraps {
        while end > 0 {
            let c = &r[Column(end - 1)];
            if (c.c == ' ' || c.c == '\0')
                && c.bg == Color::Named(NamedColor::Background)
                && !c
                    .flags
                    .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT)
            {
                end -= 1;
            } else {
                break;
            }
        }
    }
    for x in 0..end {
        let c = &r[Column(x)];
        if c.flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        let p = pen(c);
        if *cur != Some(p) {
            sgr(out, c);
            *cur = Some(p);
        }
        out.push(if c.c == '\0' { ' ' } else { c.c });
        if let Some(z) = c.zerowidth() {
            out.extend(z.iter());
        }
    }
    wraps
}

fn modes(out: &mut String, m: TermMode) {
    for (flag, seq) in [
        (TermMode::APP_CURSOR, "\x1b[?1h"),
        (TermMode::APP_KEYPAD, "\x1b="),
        (TermMode::MOUSE_REPORT_CLICK, "\x1b[?1000h"),
        (TermMode::MOUSE_DRAG, "\x1b[?1002h"),
        (TermMode::MOUSE_MOTION, "\x1b[?1003h"),
        (TermMode::UTF8_MOUSE, "\x1b[?1005h"),
        (TermMode::SGR_MOUSE, "\x1b[?1006h"),
        (TermMode::FOCUS_IN_OUT, "\x1b[?1004h"),
        (TermMode::BRACKETED_PASTE, "\x1b[?2004h"),
        (TermMode::INSERT, "\x1b[4h"),
        (TermMode::LINE_FEED_NEW_LINE, "\x1b[20h"),
    ] {
        if m.contains(flag) {
            out.push_str(seq);
        }
    }
    if !m.contains(TermMode::SHOW_CURSOR) {
        out.push_str("\x1b[?25l");
    }
    if !m.contains(TermMode::LINE_WRAP) {
        out.push_str("\x1b[?7l");
    }
    if !m.contains(TermMode::ALTERNATE_SCROLL) {
        out.push_str("\x1b[?1007l");
    }
}

/// Write the terminal out as a stream that rebuilds it in a fresh `Term` of the same size.
/// Leaves `term` on its primary screen (it is about to be dropped).
pub fn dump(term: &mut Term<Proxy>) -> String {
    let mode = *term.mode();
    let mut alt = None;
    if mode.contains(TermMode::ALT_SCREEN) {
        let g = term.grid();
        let mut s = String::new();
        let mut cur = None;
        for l in 0..g.screen_lines() {
            s.push_str(&format!("\x1b[{};1H", l + 1));
            row(&mut s, g, Line(l as i32), true, &mut cur);
        }
        alt = Some((s, g.cursor.point));
        term.swap_alt();
    }
    let g = term.grid();
    let mut out = String::from("\x1b[0m\x1b[H\x1b[2J");
    let mut cur = None;
    let (top, bottom) = (g.topmost_line().0, g.bottommost_line().0);
    for l in top..=bottom {
        let wraps = row(&mut out, g, Line(l), true, &mut cur);
        if l != bottom && !wraps {
            out.push_str("\x1b[0m\r\n");
            cur = None;
        }
    }
    let p = g.cursor.point;
    out.push_str(&format!("\x1b[0m\x1b[{};{}H", p.line.0 + 1, p.column.0 + 1));
    if let Some((s, p)) = alt {
        out.push_str("\x1b[?1049h");
        out.push_str(&s);
        out.push_str(&format!("\x1b[0m\x1b[{};{}H", p.line.0 + 1, p.column.0 + 1));
    }
    modes(&mut out, mode);
    let st = term.cursor_style();
    let n = match st.shape {
        CursorShape::Block | CursorShape::HollowBlock | CursorShape::Hidden => 2,
        CursorShape::Underline => 4,
        CursorShape::Beam => 6,
    } - st.blinking as i32;
    out.push_str(&format!("\x1b[{n} q"));
    out
}
