//! Terminal output helpers (ANSI colours) and blocking line input.

use std::io::{self, BufRead, Write};

pub const RESET: &str = "\x1b[0m";
pub const DIM: &str = "\x1b[2m";
pub const BOLD: &str = "\x1b[1m";
pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const MAGENTA: &str = "\x1b[35m";
pub const CYAN: &str = "\x1b[36m";

pub fn init() {
    let _ = enable_ansi_support::enable_ansi_support();
}

pub fn flush() {
    let _ = io::stdout().flush();
}

/// Read one line from stdin. None on EOF. One thread reads for the whole
/// program, so a wait that is given up (Ctrl+C at an approval prompt) doesn't
/// swallow the next line the user types.
pub async fn read_line(prompt: String) -> Option<String> {
    use tokio::sync::{mpsc, Mutex, OnceCell};
    static LINES: OnceCell<Mutex<mpsc::UnboundedReceiver<String>>> = OnceCell::const_new();
    let lines = LINES
        .get_or_init(|| async {
            let (tx, rx) = mpsc::unbounded_channel();
            std::thread::spawn(move || loop {
                let mut line = String::new();
                match io::stdin().lock().read_line(&mut line) {
                    Ok(0) | Err(_) => return,
                    Ok(_) if tx.send(line.trim_end_matches(['\r', '\n']).to_string()).is_err() => return,
                    Ok(_) => {}
                }
            });
            Mutex::new(rx)
        })
        .await;
    print!("{prompt}");
    flush();
    lines.lock().await.recv().await
}

/// First `max_lines` lines of `s`, with a count of what was cut.
pub fn preview(s: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let mut out: Vec<String> = lines
        .iter()
        .take(max_lines)
        .map(|l| if l.chars().count() > 160 { format!("{}…", l.chars().take(160).collect::<String>()) } else { l.to_string() })
        .collect();
    if lines.len() > max_lines {
        out.push(format!("… +{} lines", lines.len() - max_lines));
    }
    out.join("\n")
}

pub fn indent(s: &str, prefix_first: &str, prefix_rest: &str) -> String {
    s.lines()
        .enumerate()
        .map(|(i, l)| format!("{}{}", if i == 0 { prefix_first } else { prefix_rest }, l))
        .collect::<Vec<_>>()
        .join("\n")
}
