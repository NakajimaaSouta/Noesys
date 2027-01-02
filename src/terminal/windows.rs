//! A shell in a console without a window ("ConPTY"): Windows writes what the console shows as text
//! with commands, like any other terminal.

use anyhow::{Context, Result};
use std::fs::File;
use std::io::Write;
use std::os::windows::{ffi::OsStrExt, io::{AsRawHandle, FromRawHandle, OwnedHandle}};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, ResizePseudoConsole, SetConsoleCtrlHandler, COORD, HPCON};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::*;

/// A shell that is still coming up doesn't hear that its console closes, and would stay for ever. So
/// for its first milliseconds it is in a job, and ends with that: when it is closed, and when Noesys ends.
const YOUNG: u32 = 3000;

pub struct Pty {
    console: Mutex<Option<HPCON>>,
    keys: Mutex<File>,
    process: OwnedHandle,
    young: Mutex<Option<OwnedHandle>>,
}

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// A pipe: the end to read from, and the one to write to.
fn pipe() -> Result<(OwnedHandle, OwnedHandle)> {
    let (mut from, mut to) = (HANDLE::default(), HANDLE::default());
    unsafe {
        CreatePipe(&mut from, &mut to, None, 0)?;
        Ok((OwnedHandle::from_raw_handle(from.0), OwnedHandle::from_raw_handle(to.0)))
    }
}

/// A job with a process in it, and all that this starts. They end when nobody holds the job any more.
fn job(process: &OwnedHandle) -> windows::core::Result<OwnedHandle> {
    unsafe {
        let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, None)?.0);
        limit(&job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)?;
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(process.as_raw_handle()))?;
        Ok(job)
    }
}

fn limit(job: &OwnedHandle, more: JOB_OBJECT_LIMIT) -> windows::core::Result<()> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // Some programs start others outside of the job they are in, and fail where that is not allowed.
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK | more;
    unsafe { SetInformationJobObject(HANDLE(job.as_raw_handle()), JobObjectExtendedLimitInformation, &limits as *const _ as _, std::mem::size_of_val(&limits) as u32) }
}

fn size(cols: usize, rows: usize) -> COORD {
    COORD { X: cols as i16, Y: rows as i16 }
}

impl Pty {
    /// Start a shell. Returns it, and what it shows.
    pub fn start(program: &Path, args: &[String], folder: &Path, more: &[(&str, &str)], cols: usize, rows: usize) -> Result<(Pty, File)> {
        let (console_in, keys) = pipe()?;
        let (out, console_out) = pipe()?;
        let console = unsafe { CreatePseudoConsole(size(cols, rows), HANDLE(console_in.as_raw_handle()), HANDLE(console_out.as_raw_handle()), 0) }.context("Windows has no console for it")?;
        // From here on it is closed when something fails.
        let close = |e: windows::core::Error| {
            unsafe { ClosePseudoConsole(console) };
            e
        };
        let mut line = wide(std::iter::once(format!("\"{}\"", program.display())).chain(args.iter().cloned()).collect::<Vec<_>>().join(" "));
        let mut all: Vec<_> = std::env::vars_os().filter(|(k, _)| !more.iter().any(|(m, _)| k.eq_ignore_ascii_case(m))).collect();
        all.extend(more.iter().map(|(k, v)| (k.into(), v.into())));
        let mut env: Vec<u16> = all.iter().flat_map(|(k, v)| k.encode_wide().chain([b'=' as u16]).chain(v.encode_wide()).chain([0]).collect::<Vec<_>>()).collect();
        env.push(0);
        let folder = wide(folder);
        let mut info = PROCESS_INFORMATION::default();
        unsafe {
            // What starts Noesys can have turned Ctrl+C off for it, and the shell would inherit that.
            let _ = SetConsoleCtrlHandler(None, false);
            let mut bytes = 0;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes); // says how much it needs
            let mut room = vec![0u64; bytes.div_ceil(8)];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(room.as_mut_ptr() as _);
            InitializeProcThreadAttributeList(Some(list), 1, None, &mut bytes).map_err(close)?;
            let started = UpdateProcThreadAttribute(list, 0, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize, Some(console.0 as _), std::mem::size_of::<HPCON>(), None, None).and_then(|_| {
                let mut start = STARTUPINFOEXW { lpAttributeList: list, ..Default::default() };
                start.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
                // Without this it would get the input and output of Noesys, where these lead to a file.
                start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
                CreateProcessW(
                    PCWSTR::null(),
                    Some(PWSTR(line.as_mut_ptr())),
                    None,
                    None,
                    false,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
                    Some(env.as_ptr() as _),
                    PCWSTR(folder.as_ptr()),
                    &start.StartupInfo,
                    &mut info,
                )
            });
            DeleteProcThreadAttributeList(list);
            started.map_err(close).with_context(|| format!("{} could not be started", program.display()))?;
            let (process, thread) = (OwnedHandle::from_raw_handle(info.hProcess.0), OwnedHandle::from_raw_handle(info.hThread.0));
            let young = Mutex::new(job(&process).ok());
            ResumeThread(HANDLE(thread.as_raw_handle()));
            Ok((Pty { console: Mutex::new(Some(console)), keys: Mutex::new(File::from(keys)), process, young }, File::from(out)))
        }
    }

    pub fn write(&self, text: &[u8]) -> std::io::Result<()> {
        self.keys.lock().unwrap_or_else(|e| e.into_inner()).write_all(text)
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        if let Some(console) = *self.console.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = unsafe { ResizePseudoConsole(console, size(cols, rows)) };
        }
    }

    /// Wait until the shell has ended. Returns its code.
    pub fn wait(&self) -> u32 {
        let (process, mut code) = (HANDLE(self.process.as_raw_handle()), 0);
        unsafe {
            let goes_on = WaitForSingleObject(process, YOUNG) == WAIT_TIMEOUT;
            // From now on the console is enough. What was started here can outlive it, such as an editor.
            if let Some(job) = self.young.lock().unwrap_or_else(|e| e.into_inner()).take() {
                if limit(&job, JOB_OBJECT_LIMIT::default()).is_err() {
                    std::mem::forget(job); // or else they would end now
                }
            }
            if goes_on {
                WaitForSingleObject(process, INFINITE);
            }
            let _ = GetExitCodeProcess(process, &mut code);
        }
        code
    }

    /// Close the console, and so end all that runs in it. Before Windows 11 24H2 this waits until
    /// everything it still shows is read.
    pub fn close(&self) {
        drop(self.young.lock().unwrap_or_else(|e| e.into_inner()).take());
        let console = self.console.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(console) = console {
            unsafe { ClosePseudoConsole(console) };
        }
    }
}

/// The shells of this computer, the usual one first: id, name, program and arguments.
pub fn shells() -> Vec<(&'static str, &'static str, PathBuf, Vec<String>)> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from).unwrap_or_default();
    let system = var("SystemRoot").join("System32");
    let git = [var("ProgramFiles"), var("LOCALAPPDATA").join("Programs")].map(|p| p.join(r"Git\bin\bash.exe"));
    let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect();
    let mut all = vec![
        ("pwsh", "PowerShell 7", super::find("pwsh.exe").unwrap_or_default(), args(&["-NoLogo"])),
        ("powershell", "PowerShell", system.join(r"WindowsPowerShell\v1.0\powershell.exe"), args(&["-NoLogo"])),
        ("cmd", "Command Prompt", system.join("cmd.exe"), args(&[])),
    ];
    all.extend(git.into_iter().find(|p| p.is_file()).map(|p| ("bash", "Git Bash", p, args(&["--login", "-i"]))));
    all.retain(|s| s.2.is_file());
    all
}
