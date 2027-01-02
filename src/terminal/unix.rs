//! A shell in a terminal of its own ("pseudo-terminal"), as every terminal program on Linux and
//! macOS starts it.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::{Error, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

pub struct Pty {
    /// The side of the terminal: what is written here is typed.
    master: File,
    pid: i32,
    child: Mutex<Option<Child>>,
}

fn size(cols: usize, rows: usize) -> libc::winsize {
    libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 }
}

impl Pty {
    /// Start a shell. Returns it, and what it shows.
    pub fn start(program: &Path, args: &[String], folder: &Path, more: &[(&str, &str)], cols: usize, rows: usize) -> Result<(Pty, File)> {
        let (mut master, mut slave) = (0, 0);
        let mut size = size(cols, rows);
        let (master, slave) = unsafe {
            if libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) != 0 {
                return Err(Error::last_os_error()).context("the system has no terminal for it");
            }
            // Other programs that Noesys starts mustn't keep them open.
            libc::fcntl(master, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(slave, libc::F_SETFD, libc::FD_CLOEXEC);
            (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
        };
        let mut shell = Command::new(program);
        shell.args(args).current_dir(folder).env("TERM", "xterm-256color").envs(more.iter().copied());
        shell.stdin(Stdio::from(slave.try_clone()?)).stdout(Stdio::from(slave.try_clone()?)).stderr(Stdio::from(slave));
        // The first of a session of its own, which this terminal belongs to: so Ctrl+C reaches it.
        unsafe {
            shell.pre_exec(|| if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 { Err(Error::last_os_error()) } else { Ok(()) });
        }
        let child = shell.spawn().with_context(|| format!("{} could not be started", program.display()))?;
        let master = File::from(master);
        let out = master.try_clone()?;
        Ok((Pty { master, pid: child.id() as i32, child: Mutex::new(Some(child)) }, out))
    }

    pub fn write(&self, text: &[u8]) -> std::io::Result<()> {
        (&self.master).write_all(text)
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size(cols, rows)) };
    }

    /// Wait until the shell has ended. Returns its code.
    pub fn wait(&self) -> u32 {
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        let status = child.and_then(|mut c| c.wait().ok());
        status.and_then(|s| s.code().or_else(|| s.signal().map(|n| 128 + n))).unwrap_or(0) as u32
    }

    /// Hang up, as when the window of a terminal is closed. What doesn't listen is ended.
    pub fn close(&self) {
        unsafe {
            if libc::killpg(self.pid, libc::SIGHUP) != 0 {
                return; // it has ended already
            }
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(50));
                if libc::killpg(self.pid, 0) != 0 {
                    return;
                }
            }
            libc::killpg(self.pid, libc::SIGKILL);
        }
    }
}

/// The shells of this computer, the user's own first: id, name, program and arguments.
pub fn shells() -> Vec<(&'static str, &'static str, PathBuf, Vec<String>)> {
    let own = std::env::var_os("SHELL").map(PathBuf::from).filter(|p| p.is_file());
    let named = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut all = Vec::new();
    for (id, name) in [("bash", "bash"), ("zsh", "zsh"), ("fish", "fish"), ("sh", "sh")] {
        let mine = own.clone().filter(|p| named(p) == id);
        if let Some(program) = mine.clone().or_else(|| super::find(id)) {
            all.insert(if mine.is_some() { 0 } else { all.len() }, (id, name, program, Vec::new()));
        }
    }
    if let Some(program) = own.filter(|p| !all.iter().any(|s: &(_, _, PathBuf, _)| s.2 == *p)) {
        all.insert(0, ("own", "Shell", program, Vec::new()));
    }
    all
}
