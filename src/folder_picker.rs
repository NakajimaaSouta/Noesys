//! The system's own "choose a folder" window. A web page can't open one that
//! tells it the path, so the server does; only for pages on the same computer.

pub const AVAILABLE: bool = cfg!(windows);

/// Ask the user for a folder, starting at `start`. None when they cancel.
/// Blocks until the window is closed: call it from a thread of its own.
#[cfg(windows)]
pub fn pick(start: &std::path::Path) -> anyhow::Result<Option<std::path::PathBuf>> {
    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PICKFOLDERS, SIGDN_FILESYSPATH};
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GetForegroundWindow, GetWindowThreadProcessId, WINDOW_EX_STYLE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP};

    /// Undone in reverse order, whichever way the function ends.
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    struct Helper(HWND);
    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let _com = Com;

        // In the desktop app the picker belongs to Noesys's window. For a page in a
        // browser, an invisible topmost window keeps it from opening behind that.
        let front = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(front, Some(&mut process));
        let helper = if process == GetCurrentProcessId() {
            None
        } else {
            let style: WINDOW_EX_STYLE = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
            Some(Helper(CreateWindowExW(style, w!("STATIC"), w!("Noesys"), WS_POPUP, 0, 0, 0, 0, None, None, None, None)?))
        };

        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR)?;
        dialog.SetTitle(w!("Choose the working folder"))?;
        // The shell only knows paths with backslashes.
        let start = HSTRING::from(start.to_string_lossy().replace('/', "\\"));
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&start, None) {
            dialog.SetFolder(&item)?;
        }
        match dialog.Show(Some(helper.as_ref().map_or(front, |h| h.0))) {
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            r => r?,
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Some(path?.into()))
    }
}

#[cfg(not(windows))]
pub fn pick(_start: &std::path::Path) -> anyhow::Result<Option<std::path::PathBuf>> {
    anyhow::bail!("there is no folder picker on this system")
}
