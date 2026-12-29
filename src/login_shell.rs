//! Linux and macOS: started from the menu or with a double-click, the app doesn't get what the
//! user's shell sets up, such as the PATH to their Node or Rust, and API keys. The commands
//! that the agent runs need it, so ask that shell, like VS Code does.

use crate::tools::ProcessTree;
use std::ffi::{OsStr, OsString};
use std::io::{IsTerminal, Read};
use std::os::unix::{ffi::OsStringExt, process::CommandExt};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Printed before and after the list, because startup files can print something too.
const MARK: &str = "noesys-environment";

/// Take over what the user's shell sets up, unless Noesys was started from a terminal. Call it
/// before other threads start: they may read the environment at any time.
pub fn use_environment() {
    if std::io::stdin().is_terminal() || std::io::stdout().is_terminal() || std::io::stderr().is_terminal() {
        return;
    }
    let Some(shell) = std::env::var_os("SHELL").filter(|s| !s.is_empty()) else { return };
    let path = std::env::var_os("PATH").unwrap_or_default();
    for (name, value) in ask(Command::new(shell), Duration::from_secs(5)).unwrap_or_default() {
        let value = if name == "PATH" { both(&value, &path) } else { value };
        std::env::set_var(name, value);
    }
}

/// The folders of the shell's PATH, then those that only the desktop's has: a login shell may
/// start its PATH anew.
fn both(shell: &OsStr, desktop: &OsStr) -> OsString {
    let mut all: Vec<_> = std::env::split_paths(shell).collect();
    for dir in std::env::split_paths(desktop) {
        if !all.contains(&dir) {
            all.push(dir);
        }
    }
    std::env::join_paths(all).unwrap_or_else(|_| shell.into())
}

/// The variables that `shell` has after its startup files, or None if it doesn't tell in time.
fn ask(mut shell: Command, wait: Duration) -> Option<Vec<(OsString, OsString)>> {
    let script = format!("printf '{MARK}\\0'; command env -0; printf '{MARK}\\0'");
    shell.args(["-l", "-i", "-c", &script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // In a session of its own it has no terminal. With the one of a `nohup noesys app &`, it
    // would stop until it is brought to the front.
    unsafe {
        shell.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = shell.spawn().ok()?;
    let mut tree = ProcessTree::new(Some(child.id()));
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut text, mut part) = (Vec::new(), [0; 8192]);
        // Not to the end: what a startup file leaves running can keep the output open.
        while let Ok(n @ 1..) = out.read(&mut part) {
            text.extend_from_slice(&part[..n]);
            if let Some(found) = variables(&text) {
                let _ = tx.send(found);
                break;
            }
        }
    });
    let found = rx.recv_timeout(wait).ok();
    if found.is_some() {
        tree.finished();
    }
    drop(tree); // a shell that didn't answer ends here
    std::thread::spawn(move || child.wait());
    found
}

/// What stands between the two marks, once both are there.
fn variables(text: &[u8]) -> Option<Vec<(OsString, OsString)>> {
    let mark = format!("{MARK}\0").into_bytes();
    let find = |t: &[u8]| t.windows(mark.len()).position(|w| w == mark);
    let list = &text[find(text)? + mark.len()..];
    let list = &list[..find(list)?];
    let pair = |v: &[u8]| {
        let at = v.iter().position(|b| *b == b'=').filter(|at| *at > 0)?;
        let name = OsString::from_vec(v[..at].to_vec());
        // These are about that shell itself.
        let own = ["PWD", "OLDPWD", "SHLVL", "_"].iter().any(|n| name == *n);
        (!own).then(|| (name, OsString::from_vec(v[at + 1..].to_vec())))
    };
    Some(list.split(|b| *b == 0).filter_map(pair).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn the_shell_tells_what_its_startup_files_set() {
        let base = std::env::temp_dir().join(format!("noesys-test-shell-{}", std::process::id()));
        let shell = |name: &str, profile: &str| {
            let home = base.join(name);
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join(".profile"), profile).unwrap();
            let mut c = Command::new("sh");
            c.env("HOME", home).env_remove("ENV");
            c
        };
        let long = Duration::from_secs(20);
        // It greets the user, sets a value of two lines, and leaves something running.
        let usual = "echo Welcome\nexport PATH=\"/my/node:$PATH\" NOESYS_TEST_KEY='a = b\nc'\nsleep 3 &\n";
        let t0 = Instant::now();
        let found = ask(shell("usual", usual), long).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(3), "waited for what was left running");
        let get = |n: &str| found.iter().find(|(k, _)| k == n).and_then(|(_, v)| v.to_str());
        assert_eq!(get("NOESYS_TEST_KEY"), Some("a = b\nc"));
        assert!(get("PATH").unwrap().starts_with("/my/node:"));
        assert_eq!((get("PWD"), get("SHLVL")), (None, None));

        // One that waits for something, ends early or doesn't exist doesn't keep Noesys from opening.
        let t0 = Instant::now();
        assert_eq!(ask(shell("stuck", "sleep 30"), Duration::from_millis(300)), None);
        assert!(t0.elapsed() < Duration::from_secs(5), "waited for a shell that is stuck");
        assert_eq!(ask(shell("ends", "exit 0"), long), None);
        assert_eq!(ask(Command::new("/no/such/shell"), long), None);
        std::fs::remove_dir_all(base).unwrap();

        assert_eq!(both("/node:/usr/bin".as_ref(), "/usr/bin:/snap/bin".as_ref()), "/node:/usr/bin:/snap/bin");
    }
}
