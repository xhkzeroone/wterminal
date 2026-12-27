//! One running terminal: the shell's PTY, the VT state (`alacritty_terminal::Term`), a reader
//! thread that feeds the PTY output into the parser and a writer thread for input.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::{CursorShape, CursorStyle, Processor};

use crate::colors::{self, Scheme};
use crate::pty::{self, Pty, WinSize};

/// Terminal size for `alacritty_terminal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: usize,
    pub rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// State shared between the terminal's event proxy (called by the parser on the reader thread)
/// and the UI.
pub struct Shared {
    writer: Mutex<Option<Sender<Vec<u8>>>>,
    pub title: Mutex<Option<String>>,
    /// Texts a program put on the clipboard with OSC 52.
    pub clipboard: Mutex<Vec<String>>,
    pub bell: AtomicBool,
    win: Mutex<WindowSize>,
    scheme: Mutex<Scheme>,
    ctx: egui::Context,
}

impl Shared {
    fn write(&self, b: Vec<u8>) {
        if let Some(w) = self.writer.lock().unwrap().as_ref() {
            let _ = w.send(b);
        }
    }
}

#[derive(Clone)]
pub struct Proxy(pub Arc<Shared>);

impl EventListener for Proxy {
    fn send_event(&self, ev: Event) {
        let s = &self.0;
        match ev {
            Event::PtyWrite(t) => s.write(t.into_bytes()),
            Event::Title(t) => *s.title.lock().unwrap() = Some(t),
            Event::ResetTitle => *s.title.lock().unwrap() = None,
            Event::ClipboardStore(_, t) => s.clipboard.lock().unwrap().push(t),
            Event::ClipboardLoad(_, f) => s.write(f("").into_bytes()),
            Event::ColorRequest(i, f) => {
                let sc = s.scheme.lock().unwrap().clone();
                let c = colors::slot(&sc, &Default::default(), i);
                s.write(f(colors::rgb(c)).into_bytes());
            }
            Event::TextAreaSizeRequest(f) => {
                let w = *s.win.lock().unwrap();
                s.write(f(w).into_bytes());
            }
            Event::Bell => s.bell.store(true, Ordering::Relaxed),
            _ => {}
        }
        s.ctx.request_repaint();
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct Options {
    pub scrollback: usize,
    pub cursor: CursorShape,
    pub blink: bool,
}

fn config(o: &Options) -> Config {
    Config {
        scrolling_history: o.scrollback,
        default_cursor_style: CursorStyle {
            shape: o.cursor,
            blinking: o.blink,
        },
        kitty_keyboard: false,
        ..Default::default()
    }
}

pub struct Session {
    pub id: u64,
    pub term: Arc<FairMutex<Term<Proxy>>>,
    pub pty: Pty,
    pub shared: Arc<Shared>,
    /// Profile this terminal was started from (name), for "duplicate" and the tab icon.
    pub profile: String,
    /// Exit code of the shell, once it is gone.
    pub exited: Arc<Mutex<Option<i32>>>,
    stop: Arc<AtomicBool>,
    reader: Mutex<Option<JoinHandle<()>>>,
    size: Mutex<(Size, WinSize)>,
    handed_off: AtomicBool,
}

impl Session {
    pub fn spawn(
        ctx: &egui::Context,
        cmd: &pty::Command,
        profile: &str,
        size: Size,
        opts: &Options,
        scheme: &Scheme,
    ) -> io::Result<Arc<Session>> {
        let ws = WinSize {
            cols: size.cols as u16,
            rows: size.rows as u16,
            cell_w: 8,
            cell_h: 16,
        };
        let pty = Pty::spawn(cmd, ws, &[("WTERMINAL", "1".into())])?;
        Self::start(ctx, pty, profile, size, opts, scheme, None)
    }

    /// Terminal taken over from another window: `replay` restores screen, history and modes.
    pub fn adopt(
        ctx: &egui::Context,
        fd: OwnedFd,
        pid: libc::pid_t,
        profile: &str,
        size: Size,
        opts: &Options,
        scheme: &Scheme,
        replay: Vec<u8>,
        title: Option<String>,
    ) -> io::Result<Arc<Session>> {
        let pty = Pty::adopt(fd, pid);
        let s = Self::start(ctx, pty, profile, size, opts, scheme, Some(replay))?;
        *s.shared.title.lock().unwrap() = title;
        Ok(s)
    }

    fn start(
        ctx: &egui::Context,
        pty: Pty,
        profile: &str,
        size: Size,
        opts: &Options,
        scheme: &Scheme,
        replay: Option<Vec<u8>>,
    ) -> io::Result<Arc<Session>> {
        let rfd = pty.master.try_clone()?;
        let wfd = pty.master.try_clone()?;
        let (tx, rx) = channel::<Vec<u8>>();
        let shared = Arc::new(Shared {
            writer: Mutex::new(Some(tx)),
            title: Mutex::new(None),
            clipboard: Mutex::new(vec![]),
            bell: AtomicBool::new(false),
            win: Mutex::new(WindowSize {
                num_lines: size.rows as u16,
                num_cols: size.cols as u16,
                cell_width: 8,
                cell_height: 16,
            }),
            scheme: Mutex::new(scheme.clone()),
            ctx: ctx.clone(),
        });
        let mut term = Term::new(config(opts), &size, Proxy(shared.clone()));
        let mut parser: Processor = Processor::new();
        if let Some(r) = replay {
            // replies to queries in the replayed stream must not reach the shell
            let w = shared.writer.lock().unwrap().take();
            parser.advance(&mut term, &r);
            *shared.writer.lock().unwrap() = w;
        }
        let term = Arc::new(FairMutex::new(term));

        std::thread::Builder::new()
            .name("wterminal-writer".into())
            .spawn(move || {
                for b in rx {
                    if write_all(&wfd, &b).is_err() {
                        break;
                    }
                }
            })?;

        let stop = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(Mutex::new(None));
        let reader = {
            let (term, stop, exited, ctx) =
                (term.clone(), stop.clone(), exited.clone(), ctx.clone());
            let (pid, own) = (pty.pid, pty.own_child);
            std::thread::Builder::new()
                .name("wterminal-reader".into())
                .spawn(move || {
                    read_loop(rfd, &term, &mut parser, &stop, &ctx);
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    // EOF: the shell is gone (or closed the terminal); fetch its exit code
                    let mut code = 0;
                    if own {
                        let until = Instant::now() + Duration::from_secs(2);
                        loop {
                            if let Some(c) = pty::try_wait(pid) {
                                code = c;
                                break;
                            }
                            if Instant::now() > until {
                                pty::add_orphan(pid);
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(15));
                        }
                    }
                    *exited.lock().unwrap() = Some(code);
                    ctx.request_repaint();
                })?
        };
        let ws = WinSize {
            cols: size.cols as u16,
            rows: size.rows as u16,
            cell_w: 8,
            cell_h: 16,
        };
        Ok(Arc::new(Session {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            term,
            pty,
            shared,
            profile: profile.to_owned(),
            exited,
            stop,
            reader: Mutex::new(Some(reader)),
            size: Mutex::new((size, ws)),
            handed_off: AtomicBool::new(false),
        }))
    }

    pub fn write(&self, b: impl Into<Vec<u8>>) {
        let b = b.into();
        if !b.is_empty() {
            self.shared.write(b);
        }
    }

    pub fn title(&self) -> Option<String> {
        self.shared.title.lock().unwrap().clone()
    }

    pub fn exit_code(&self) -> Option<i32> {
        *self.exited.lock().unwrap()
    }

    pub fn size(&self) -> Size {
        self.size.lock().unwrap().0
    }

    /// New size in cells (and cell size in pixels, for programs that ask).
    pub fn resize(&self, size: Size, cell_w: u16, cell_h: u16) {
        let ws = WinSize {
            cols: size.cols as u16,
            rows: size.rows as u16,
            cell_w,
            cell_h,
        };
        let mut cur = self.size.lock().unwrap();
        if cur.0 == size && cur.1 == ws {
            return;
        }
        *cur = (size, ws);
        *self.shared.win.lock().unwrap() = WindowSize {
            num_lines: ws.rows,
            num_cols: ws.cols,
            cell_width: cell_w,
            cell_height: cell_h,
        };
        self.term.lock().resize(size);
        self.pty.resize(ws);
    }

    /// A password is being typed: the input method is told (no suggestions, nothing learnt).
    pub fn password_input(&self) -> bool {
        self.pty.password_input()
    }

    pub fn set_scheme(&self, s: &Scheme) {
        *self.shared.scheme.lock().unwrap() = s.clone();
    }

    pub fn set_options(&self, o: &Options) {
        self.term.lock().set_options(config(o));
    }

    /// Stop reading: the PTY goes to another window. Returns once the reader thread is done,
    /// so nothing more is read here.
    pub fn freeze(&self) {
        self.handed_off.store(true, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.reader.lock().unwrap().take() {
            let _ = h.join();
        }
        // input typed meanwhile is lost, like in any hand-over
        *self.shared.writer.lock().unwrap() = None;
        if self.pty.own_child {
            pty::add_orphan(self.pty.pid);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        *self.shared.writer.lock().unwrap() = None;
        if !self.handed_off.load(Ordering::Relaxed) && self.exit_code().is_none() {
            self.pty.hangup();
            if self.pty.own_child {
                pty::add_orphan(self.pty.pid);
            }
        }
    }
}

fn write_all(fd: &OwnedFd, mut b: &[u8]) -> io::Result<()> {
    while !b.is_empty() {
        let n = unsafe { libc::write(fd.as_raw_fd(), b.as_ptr().cast(), b.len()) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        b = &b[n as usize..];
    }
    Ok(())
}

fn read_loop(
    fd: OwnedFd,
    term: &FairMutex<Term<Proxy>>,
    parser: &mut Processor,
    stop: &AtomicBool,
    ctx: &egui::Context,
) {
    let mut buf = vec![0u8; 1 << 16];
    let raw = fd.as_raw_fd();
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // wake up at least every 100 ms (to notice `stop`) or when a synchronized update times out
        let deadline = parser.sync_timeout().sync_timeout();
        let wait = deadline.map_or(100, |d| {
            d.saturating_duration_since(Instant::now())
                .as_millis()
                .min(100) as i32
        });
        let mut p = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut p, 1, wait) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if r == 0 {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                let mut t = term.lock_unfair();
                parser.stop_sync(&mut *t);
                drop(t);
                ctx.request_repaint();
            }
            continue;
        }
        if p.revents & libc::POLLIN == 0 && p.revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            return;
        }
        let n = unsafe { libc::read(raw, buf.as_mut_ptr().cast(), buf.len()) };
        if n == 0 {
            return;
        }
        if n < 0 {
            let e = io::Error::last_os_error();
            if matches!(
                e.kind(),
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
            ) {
                continue;
            }
            return; // EIO: the slave side is closed
        }
        let mut t = term.lock_unfair();
        parser.advance(&mut *t, &buf[..n as usize]);
        drop(t);
        ctx.request_repaint();
    }
}
