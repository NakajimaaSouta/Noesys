//! Addresses: what was typed in the address bar, and what a tab may open.

use crate::permissions::{asked_path, on_network, real_path};
use reqwest::Url;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

/// Search engines: the name in the settings, the name people know, the address for %s.
pub const ENGINES: [(&str, &str, &str); 6] = [
    ("google", "Google", "https://www.google.com/search?q=%s"),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q=%s"),
    ("bing", "Bing", "https://www.bing.com/search?q=%s"),
    ("brave", "Brave Search", "https://search.brave.com/search?q=%s"),
    ("startpage", "Startpage", "https://www.startpage.com/sp/search?query=%s"),
    ("ecosia", "Ecosia", "https://www.ecosia.org/search?q=%s"),
];

/// Where to go.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub url: String,
    /// It was typed without "https://", so this is worth a try when there is no answer.
    pub or: Option<String>,
}

fn to(url: impl Into<String>) -> Target {
    Target { url: url.into(), or: None }
}

/// The search for some words.
pub fn search(words: &str, engine: &str) -> String {
    let own = Some(engine).filter(|e| e.starts_with("http") && e.contains("%s"));
    let address = own.or_else(|| ENGINES.iter().find(|(id, ..)| *id == engine).map(|e| e.2)).unwrap_or(ENGINES[0].2);
    // Url writes the words the way an address needs them.
    let query = Url::parse_with_params("http://x/", [("q", words)]).ok().and_then(|u| u.query().map(|q| q[2..].to_string()));
    address.replace("%s", &query.unwrap_or_default())
}

/// What somebody typed: an address, a file, or words to search for.
pub fn typed(text: &str, engine: &str) -> Target {
    match text.trim() {
        "" => to(""),
        // With a "?" in front they are words, whatever they look like.
        text if text.starts_with('?') => to(search(text[1..].trim(), engine)),
        text => address(text).unwrap_or_else(|| to(search(text, engine))),
    }
}

/// The address that `text` is, or None when it is something else.
pub fn address(text: &str) -> Option<Target> {
    let text = text.trim();
    if let Some(file) = local_file(text) {
        return Some(to(file));
    }
    let lower = text.to_lowercase();
    if ["http://", "https://", "file://", "about:", "data:", "view-source:", "edge://", "chrome://"].iter().any(|s| lower.starts_with(s)) {
        return Some(to(text));
    }
    let host = host_of(text)?;
    // Nobody has a certificate for what is near.
    Some(if near(&host) { to(format!("http://{text}")) } else { Target { url: format!("https://{text}"), or: Some(format!("http://{text}")) } })
}

/// Is it the same address, however it is written? "https://example.com" is the same as with a "/".
pub fn same(a: &str, b: &str) -> bool {
    a == b || Url::parse(a).is_ok_and(|a| Url::parse(b).is_ok_and(|b| a == b))
}

/// `C:\page.html` or `/home/me/page.html` as an address. `\\server\share\page.html` can't be anything
/// else. Whether it is there nobody asks the server: it can take half a minute to answer, and this
/// is asked for with every letter that is typed.
fn local_file(text: &str) -> Option<String> {
    let text = text.trim_matches('"');
    let path = Path::new(text);
    let is_one = if on_network(path) { text.starts_with(r"\\") } else { path.is_absolute() && path.exists() };
    is_one.then(|| Url::from_file_path(path).ok().map(String::from)).flatten()
}

/// The host when `text` is an address without "https://", such as `example.com/a b` or
/// `localhost:3000`.
fn host_of(text: &str) -> Option<String> {
    let end = text.find(['/', '?', '#']).unwrap_or(text.len());
    let (place, rest) = text.split_at(end);
    if place.is_empty() || place.contains(char::is_whitespace) || place.contains('@') && !rest.starts_with('/') {
        return None;
    }
    let url = Url::parse(&format!("http://{place}")).ok()?;
    let host = url.host_str()?.trim_end_matches('.').to_string();
    // "3.14" is the address 3.0.0.14 to a URL, but nobody means that.
    let name = place.rsplit_once('@').map_or(place, |p| p.1);
    let name = name.rsplit_once(':').filter(|(_, port)| port.parse::<u16>().is_ok()).map_or(name, |p| p.0);
    let number = name.chars().all(|c| c.is_ascii_digit() || c == '.');
    if number {
        return (name.split('.').count() == 4).then_some(host);
    }
    let has_port = name.len() < place.len();
    let ending = host.rsplit('.').next().unwrap_or("");
    let dotted = host.contains('.') && ending.chars().count() >= 2 && !ending.chars().all(|c| c.is_ascii_digit());
    (host == "localhost" || host.starts_with('[') || dotted && !is_file_name(&host, rest) || has_port && !host.is_empty()).then_some(host)
}

/// "main.rs" and "README.md" are also addresses, but who types them looks for a file.
fn is_file_name(host: &str, rest: &str) -> bool {
    const FILES: [&str; 12] = ["rs", "py", "md", "sh", "pl", "ps", "zip", "mov", "cc", "ml", "so", "js"];
    rest.is_empty() && host.split('.').count() == 2 && host.rsplit('.').next().is_some_and(|e| FILES.contains(&e))
}

/// This computer, or one at home.
fn near(host: &str) -> bool {
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    is_here(host) || [".local", ".lan", ".internal", ".test", ".home.arpa"].iter().any(|e| host.ends_with(e)) || !host.contains('.') || ip.is_ok()
}

/// Does the name mean this computer?
pub fn is_here(host: &str) -> bool {
    let host = host.trim_end_matches('.').trim_matches(['[', ']']).to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback() || ip.is_unspecified()),
        Err(_) => false,
    }
}

/// The part of an address that approvals are about: "example.com" or "localhost:3000". A
/// file's is its folder.
pub fn site(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if url.scheme() == "file" {
        return url.to_file_path().ok()?.parent().map(|p| crate::config::plain_path(p).display().to_string());
    }
    let host = url.host_str()?.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// What a tab may open.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    /// The port of this Noesys.
    pub own: u16,
    /// For a tab of the assistant: the only folder whose files it may open.
    pub root: Option<PathBuf>,
}

impl Rules {
    /// Why the tab doesn't open `url`; None: it does.
    pub fn refuse(&self, url: &str) -> Option<String> {
        // Whatever can't be read has no host either.
        let parsed = Url::parse(url).ok()?;
        // "view-source:http://…"
        if parsed.scheme() == "view-source" && self.root.is_none() {
            return self.refuse(&url["view-source:".len()..]);
        }
        // Noesys itself would answer: it has every chat, and a page that is open in a tab
        // could approve what the assistant asks for.
        if parsed.host_str().is_some_and(is_here) && parsed.port_or_known_default() == Some(self.own) {
            return Some("that is Noesys itself, which doesn't open in its own browser".into());
        }
        let root = self.root.as_ref()?;
        match parsed.scheme() {
            "http" | "https" | "blob" | "data" => None,
            "about" => None,
            "file" => {
                let inside = parsed.to_file_path().is_ok_and(|p| asked_path(&p, root).starts_with(real_path(root)));
                (!inside).then(|| "the file is outside the folder of this chat".into())
            }
            other => Some(format!("{other}: addresses are not for the assistant")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> String {
        typed(text, "duckduckgo").url
    }

    #[test]
    fn what_looks_like_an_address_is_one() {
        assert_eq!(typed("example.com", ""), Target { url: "https://example.com".into(), or: Some("http://example.com".into()) });
        assert_eq!(url(" docs.rs/tokio/latest?search=a b#x "), "https://docs.rs/tokio/latest?search=a b#x");
        assert_eq!(url("https://example.com/a"), "https://example.com/a");
        assert_eq!(url("HTTP://example.com"), "HTTP://example.com");
        assert_eq!(url("example.com:8443/x"), "https://example.com:8443/x");
        // No certificate to expect.
        for near in ["localhost", "localhost:3000/a", "127.0.0.1:8080", "192.168.1.1", "[::1]:3000", "app.localhost:5173", "nas.local", "devbox:8080"] {
            assert_eq!(typed(near, ""), to(format!("http://{near}")), "{near}");
        }
        assert_eq!(url("about:blank"), "about:blank");
        assert_eq!(url(""), "");
    }

    #[test]
    fn everything_else_is_searched_for() {
        assert_eq!(url("rust async book"), "https://duckduckgo.com/?q=rust+async+book");
        assert_eq!(url("a&b=c #1"), "https://duckduckgo.com/?q=a%26b%3Dc+%231");
        for words in ["rust", "3.14", "what is 1.5", "main.rs", "README.md", "node.js", "me@example.com", "why: because", "e.g", "1/2"] {
            assert!(url(words).starts_with("https://duckduckgo.com/"), "{words}: {}", url(words));
        }
        assert_eq!(url("? example.com"), "https://duckduckgo.com/?q=example.com");
        assert!(search("x", "google").starts_with("https://www.google.com/"));
        assert!(search("x", "nothing").starts_with("https://www.google.com/"));
        assert_eq!(search("a b", "https://find.example/?w=%s&x=1"), "https://find.example/?w=a+b&x=1");
    }

    #[test]
    fn a_file_that_is_there_opens() {
        let file = std::env::temp_dir().join(format!("noesys page {}.html", std::process::id()));
        std::fs::write(&file, "x").unwrap();
        let address = url(&format!("\"{}\"", file.display()));
        assert!(address.starts_with("file:///") && address.ends_with(".html") && !address.contains(' '), "{address}");
        std::fs::remove_file(&file).unwrap();
        assert!(!url(&file.display().to_string()).starts_with("file:"));
    }

    /// See `another_computer_is_not_asked_before_the_user`.
    #[cfg(windows)]
    #[test]
    fn a_file_on_another_computer_is_not_looked_for() {
        let began = std::time::Instant::now();
        assert_eq!(url(r"\\noesys.invalid\docs\a b.html"), "file://noesys.invalid/docs/a%20b.html");
        assert!(url("//noesys.invalid/a/b.js").starts_with("https://duckduckgo.com/"));
        let rules = Rules { own: 1, root: Some(std::env::temp_dir()) };
        assert!(rules.refuse("file://noesys.invalid/docs/a.html").is_some_and(|why| why.contains("outside")));
        assert!(began.elapsed() < std::time::Duration::from_secs(2), "{:?}", began.elapsed());
    }

    #[test]
    fn an_address_is_the_same_however_it_is_written() {
        assert!(same("https://example.com", "https://example.com/") && same("HTTP://Example.com/a b", "http://example.com/a%20b") && same("edge://x", "edge://x"));
        assert!(!same("https://example.com", "http://example.com") && !same("https://example.com/a", "https://example.com/b") && !same("x", "y"));
    }

    #[test]
    fn a_site_is_a_host_and_its_port() {
        assert_eq!(site("https://www.example.com/a?b").as_deref(), Some("example.com"));
        assert_eq!(site("http://localhost:3000/").as_deref(), Some("localhost:3000"));
        assert_eq!(site("https://example.com:443/").as_deref(), Some("example.com"));
        assert_eq!(site("about:blank"), None);
        assert_eq!(site("not an address"), None);
    }

    #[test]
    fn noesys_never_opens_itself() {
        let rules = Rules { own: 4142, root: None };
        for own in [
            "http://127.0.0.1:4142/",
            "http://localhost:4142/#/c/x",
            "http://LOCALHOST.:4142/",
            "http://a.localhost:4142/",
            "http://127.1:4142/",
            "http://2130706433:4142/",
            "http://0.0.0.0:4142/",
            "http://[::1]:4142/",
            "http://[::ffff:127.0.0.1]:4142/",
            "http://me@127.0.0.1:4142/",
            "https://127.0.0.1:4142/",
            "view-source:http://127.0.0.1:4142/",
        ] {
            assert!(rules.refuse(own).is_some(), "{own}");
        }
        for other in ["http://127.0.0.1:3000/", "https://example.com:4142/", "about:blank", "file:///C:/x.html", "edge://settings"] {
            assert!(rules.refuse(other).is_none(), "{other}");
        }
    }

    #[test]
    fn the_assistant_opens_files_of_the_chat_only() {
        let root = std::env::temp_dir().join(format!("noesys-browser-root-{}", std::process::id()));
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("a.html"), "x").unwrap();
        let rules = Rules { own: 4142, root: Some(root.clone()) };
        let file = |p: PathBuf| String::from(Url::from_file_path(p).unwrap());
        assert!(rules.refuse(&file(root.join("sub").join("a.html"))).is_none());
        assert!(rules.refuse(&file(std::env::temp_dir().join("other.html"))).is_some());
        assert!(rules.refuse(&format!("{}/../../other.html", file(root.clone()))).is_some());
        for no in ["edge://settings", "chrome://version", "view-source:https://example.com", "javascript:alert(1)", "ms-settings:", "http://localhost:4142/"] {
            assert!(rules.refuse(no).is_some(), "{no}");
        }
        for yes in ["https://example.com", "http://localhost:3000", "about:blank", "data:text/html,x"] {
            assert!(rules.refuse(yes).is_none(), "{yes}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
