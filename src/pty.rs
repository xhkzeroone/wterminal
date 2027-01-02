//! Pseudo terminal: `openpty` + `fork` + `exec` with plain libc, so the master side is an
//! ordinary file descriptor that can be handed to another wterminal process (tab moved to
//! another window) without the shell noticing.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

/// What to run in a new terminal.
#[derive(Clone, Debug)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    /// Start as a login shell (`argv[0]` = `-bash`), like most terminals do for the profile shell.
    pub login: bool,
    pub cwd: Option<PathBuf>,
}

/// Size of the terminal in cells and pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_w: u16,
    pub cell_h: u16,
}

impl WinSize {
    fn raw(&self) -> libc::winsize {
        libc::winsize {
            ws_row: self.rows,
            ws_col: self.cols,
            ws_xpixel: self.cols.saturating_mul(self.cell_w),
            ws_ypixel: self.rows.saturating_mul(self.cell_h),
        }
    }
}

pub struct Pty {
    pub master: OwnedFd,
    /// Process id of the shell (the session leader on the slave side).
    pub pid: libc::pid_t,
    /// We forked the shell ourselves (and must reap it); false for a terminal taken over from
    /// another window.
    pub own_child: bool,
}

fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in argument"))
}

impl Pty {
    pub fn spawn(cmd: &Command, size: WinSize, extra_env: &[(&str, String)]) -> io::Result<Pty> {
        // Everything the child needs is prepared before fork: only async-signal-safe calls after.
        let prog = cstr(&cmd.program)?;
        let base = Path::new(&cmd.program)
            .file_name()
            .map_or(cmd.program.clone(), |n| n.to_string_lossy().into_owned());
        let argv0 = if cmd.login { format!("-{base}") } else { base };
        let mut argv: Vec<CString> = vec![cstr(&argv0)?];
        for a in &cmd.args {
            argv.push(cstr(a)?);
        }
        let mut argv_p: Vec<*const libc::c_char> = argv.iter().map(|a| a.as_ptr()).collect();
        argv_p.push(std::ptr::null());

        let mut env: Vec<CString> = vec![];
        let skip = [
            "TERM",
            "COLORTERM",
            "TERM_PROGRAM",
            "TERM_PROGRAM_VERSION",
            "COLUMNS",
            "LINES",
            "WTERMINAL",
            "DESKTOP_STARTUP_ID",
            "XDG_ACTIVATION_TOKEN",
        ];
        for (k, v) in std::env::vars_os() {
            let k = k.to_string_lossy();
            if skip.contains(&k.as_ref()) || extra_env.iter().any(|(e, _)| *e == k) {
                continue;
            }
            if let Ok(c) = CString::new(format!("{k}={}", v.to_string_lossy())) {
                env.push(c);
            }
        }
        env.push(cstr("TERM=xterm-256color")?);
        env.push(cstr("COLORTERM=truecolor")?);
        env.push(cstr("TERM_PROGRAM=wterminal")?);
        env.push(cstr(&format!(
            "TERM_PROGRAM_VERSION={}",
            env!("CARGO_PKG_VERSION")
        ))?);
        for (k, v) in extra_env {
            env.push(cstr(&format!("{k}={v}"))?);
        }
        let mut env_p: Vec<*const libc::c_char> = env.iter().map(|e| e.as_ptr()).collect();
        env_p.push(std::ptr::null());
        let cwd = match &cmd.cwd {
            Some(d) if d.is_dir() => Some(cstr(&d.to_string_lossy())?),
            _ => std::env::var("HOME").ok().map(|h| cstr(&h)).transpose()?,
        };

        let (mut m, mut s) = (0, 0);
        let mut ws = size.raw();
        // SAFETY: plain libc calls with valid out pointers.
        if unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null(),
                &mut ws,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openpty gave us two fresh descriptors we own.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        set_cloexec(master.as_raw_fd());
        set_cloexec(slave.as_raw_fd());
        // Line discipline: UTF-8 aware erase (IUTF8), like other terminals set it.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(slave.as_raw_fd(), &mut t) == 0 {
                t.c_iflag |= libc::IUTF8;
                libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &t);
            }
        }

        // SAFETY: after fork the child only calls async-signal-safe functions, then execs.
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return Err(io::Error::last_os_error());
        }
        if pid == 0 {
            unsafe {
                let sfd = slave.as_raw_fd();
                libc::setsid();
                libc::ioctl(sfd, libc::TIOCSCTTY as _, 0);
                libc::dup2(sfd, 0);
                libc::dup2(sfd, 1);
                libc::dup2(sfd, 2);
                // close everything else (our window, sockets, the master…)
                if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) != 0 {
                    let max = libc::sysconf(libc::_SC_OPEN_MAX).clamp(256, 65536) as i32;
                    for fd in 3..max {
                        libc::close(fd);
                    }
                }
                // default signal handling for the shell
                let mut set: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut set);
                libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
                for sig in [
                    libc::SIGCHLD,
                    libc::SIGHUP,
                    libc::SIGINT,
                    libc::SIGQUIT,
                    libc::SIGTERM,
                    libc::SIGALRM,
                    libc::SIGPIPE,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                if let Some(d) = &cwd {
                    libc::chdir(d.as_ptr());
                }
                libc::execve(prog.as_ptr(), argv_p.as_ptr(), env_p.as_ptr());
                // exec failed: try through PATH
                libc::execvpe(prog.as_ptr(), argv_p.as_ptr(), env_p.as_ptr());
                libc::_exit(127);
            }
        }
        drop(slave);
        Ok(Pty {
            master,
            pid,
            own_child: true,
        })
    }

    /// A terminal whose shell was started by another wterminal process.
    pub fn adopt(master: OwnedFd, pid: libc::pid_t) -> Pty {
        set_cloexec(master.as_raw_fd());
        Pty {
            master,
            pid,
            own_child: false,
        }
    }

    pub fn resize(&self, size: WinSize) {
        let ws = size.raw();
        // SAFETY: TIOCSWINSZ with a valid winsize; the kernel sends SIGWINCH to the foreground job.
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ, &ws) };
    }

    /// Send SIGWINCH to the foreground job even when the size did not change (after a tab was
    /// moved to another window: full-screen programs redraw).
    pub fn nudge(&self) {
        let pg = self.foreground();
        if pg > 0 {
            unsafe { libc::kill(-pg, libc::SIGWINCH) };
        }
    }

    /// Process group in the foreground of the terminal (0 if unknown).
    pub fn foreground(&self) -> libc::pid_t {
        let pg = unsafe { libc::tcgetpgrp(self.master.as_raw_fd()) };
        pg.max(0)
    }

    /// Something other than the shell itself runs in the foreground (vim, ssh, a build…).
    pub fn busy(&self) -> bool {
        let pg = self.foreground();
        pg > 0 && pg != self.pid
    }

    /// The program in the foreground as its command line (`git push origin main`, `htop`),
    /// from /proc, for the close confirmation.
    pub fn foreground_name(&self) -> Option<String> {
        let pg = self.foreground();
        if pg <= 0 {
            return None;
        }
        let cmd = std::fs::read(format!("/proc/{pg}/cmdline")).ok()?;
        let mut words = cmd
            .split(|b| *b == 0)
            .filter(|w| !w.is_empty())
            .map(|w| String::from_utf8_lossy(w).into_owned());
        let first = words.next()?;
        let name = first.rsplit('/').next().unwrap_or(&first).to_owned();
        let line = std::iter::once(name).chain(words).collect::<Vec<_>>().join(" ");
        Some(if line.chars().count() > 60 {
            line.chars().take(59).collect::<String>() + "…"
        } else {
            line
        })
    }

    /// Working directory of the shell (for a new pane or tab opened next to this one).
    pub fn cwd(&self) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/cwd", self.pid)).ok()
    }

    /// The program in the terminal reads a password: what is typed is not echoed but still
    /// read line by line (sudo, ssh, passwd, `read -s`). Editors and shells turn off both.
    pub fn password_input(&self) -> bool {
        // SAFETY: tcgetattr fills a plain struct; the master shares the terminal's settings.
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(self.master.as_raw_fd(), &mut t) } != 0 {
            return false;
        }
        t.c_lflag & libc::ECHO == 0 && t.c_lflag & libc::ICANON != 0
    }

    /// Hang up the shell (closing the tab).
    pub fn hangup(&self) {
        unsafe { libc::kill(self.pid, libc::SIGHUP) };
    }

    pub fn fd(&self) -> RawFd {
        self.master.as_raw_fd()
    }
}

fn set_cloexec(fd: RawFd) {
    unsafe {
        let f = libc::fcntl(fd, libc::F_GETFD);
        if f >= 0 {
            libc::fcntl(fd, libc::F_SETFD, f | libc::FD_CLOEXEC);
        }
    }
}

/// Exit status of a child: Some(code) when it has exited (signal → 128 + n).
pub fn try_wait(pid: libc::pid_t) -> Option<i32> {
    let mut st = 0;
    let r = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
    if r == pid {
        if libc::WIFEXITED(st) {
            return Some(libc::WEXITSTATUS(st));
        }
        if libc::WIFSIGNALED(st) {
            return Some(128 + libc::WTERMSIG(st));
        }
        return Some(0);
    }
    if r < 0 {
        // not our child (any more)
        return Some(0);
    }
    None
}

/// Shells whose terminal moved to another window are still our children: reap them when they
/// exit so they do not stay zombies.
static ORPHANS: std::sync::Mutex<Vec<libc::pid_t>> = std::sync::Mutex::new(Vec::new());

pub fn add_orphan(pid: libc::pid_t) {
    ORPHANS.lock().unwrap().push(pid);
}

pub fn reap_orphans() {
    ORPHANS.lock().unwrap().retain(|&p| try_wait(p).is_none());
}

pub fn has_orphans() -> bool {
    !ORPHANS.lock().unwrap().is_empty()
}
