//! WebSearch tool: asks a search service (Brave Search, Tavily, or the user's own
//! SearXNG server) and returns title, URL and snippet of the best results.

use super::web::unescape;
use super::{ToolCtx, ToolOutput};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use reqwest::header::ACCEPT;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;

/// The most results the services give for one request.
pub const MAX_RESULTS: u32 = 20;
/// Tavily's snippets can be whole paragraphs; the model can fetch the page for more.
const MAX_SNIPPET: usize = 500;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    #[default]
    Brave,
    Tavily,
    Searxng,
}

impl Service {
    pub const ALL: [Service; 3] = [Service::Brave, Service::Tavily, Service::Searxng];

    /// Its table in `[search]`.
    pub fn id(self) -> &'static str {
        match self {
            Service::Brave => "brave",
            Service::Tavily => "tavily",
            Service::Searxng => "searxng",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Service::Brave => "Brave Search",
            Service::Tavily => "Tavily",
            Service::Searxng => "SearXNG",
        }
    }

    pub fn needs_key(self) -> bool {
        self != Service::Searxng
    }
}

/// `[search.brave]` and so on. Each service has its own, so that a key never goes
/// to another service when the user switches.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Account {
    pub api_key: Option<String>,
    /// The environment variable that holds the key, when `api_key` is not set.
    pub api_key_env: Option<String>,
    /// SearXNG: the user's server. The others have a normal address.
    pub base_url: Option<String>,
}

impl Account {
    pub fn key(&self) -> Option<String> {
        let set = |k: &String| !k.trim().is_empty();
        self.api_key.clone().filter(set).or_else(|| std::env::var(self.api_key_env.as_ref()?).ok().filter(set))
    }
}

/// `[search]` in config.toml, or Settings → Web Search.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    pub enabled: bool,
    pub provider: Service,
    /// How many results the model gets.
    pub results: u32,
    pub timeout_secs: u64,
    pub brave: Account,
    pub tavily: Account,
    pub searxng: Account,
}

impl Default for SearchConfig {
    fn default() -> Self {
        SearchConfig { enabled: false, provider: Service::Brave, results: 5, timeout_secs: 20, brave: Account::default(), tavily: Account::default(), searxng: Account::default() }
    }
}

impl SearchConfig {
    pub fn account(&self, s: Service) -> &Account {
        match s {
            Service::Brave => &self.brave,
            Service::Tavily => &self.tavily,
            Service::Searxng => &self.searxng,
        }
    }

    pub fn account_mut(&mut self, s: Service) -> &mut Account {
        match s {
            Service::Brave => &mut self.brave,
            Service::Tavily => &mut self.tavily,
            Service::Searxng => &mut self.searxng,
        }
    }

    /// The chosen service has what it needs; otherwise what is missing.
    pub fn usable(&self) -> Result<()> {
        let account = self.account(self.provider);
        if self.provider.needs_key() && account.key().is_none() {
            let env = account.api_key_env.as_deref().filter(|e| !e.is_empty());
            bail!("{} needs an API key{}", self.provider.label(), env.map(|e| format!(" (or the environment variable {e})")).unwrap_or_default());
        }
        if self.base_url().is_empty() {
            bail!("SearXNG needs the URL of your server");
        }
        Ok(())
    }

    /// Whether the model gets the tool.
    pub fn ready(&self) -> bool {
        self.enabled && self.usable().is_ok()
    }

    fn base_url(&self) -> &str {
        let normal = match self.provider {
            Service::Brave => "https://api.search.brave.com",
            Service::Tavily => "https://api.tavily.com",
            Service::Searxng => "",
        };
        let url = self.account(self.provider).base_url.as_deref().map(str::trim).filter(|u| !u.is_empty()).unwrap_or(normal).trim_end_matches('/');
        // People copy the address of SearXNG's results page.
        url.strip_suffix("/search").unwrap_or(url)
    }
}

#[derive(Debug, PartialEq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

pub struct Found {
    pub hits: Vec<Hit>,
    /// Why there may be fewer results than there should be.
    pub note: Option<String>,
}

pub async fn run(ctx: &ToolCtx, input: &Value) -> Result<ToolOutput> {
    let cfg = &ctx.config.search;
    let query = input["query"].as_str().unwrap_or("").trim();
    let found = search(cfg, query).await?;
    Ok(ToolOutput::ok(render(query, cfg.provider, &found)))
}

/// One search. Dropping it, as Stop does, closes the connection.
pub async fn search(cfg: &SearchConfig, query: &str) -> Result<Found> {
    if query.is_empty() {
        bail!("missing `query`");
    }
    cfg.usable()?;
    let (service, base) = (cfg.provider, cfg.base_url());
    let count = cfg.results.clamp(1, MAX_RESULTS);
    let key = cfg.account(service).key().unwrap_or_default();
    let mut client = reqwest::Client::builder().timeout(Duration::from_secs(cfg.timeout_secs)).user_agent(concat!("noesys/", env!("CARGO_PKG_VERSION")));
    if service.needs_key() {
        // A redirect to another host would take Brave's key header along.
        client = client.redirect(reqwest::redirect::Policy::none());
    }
    let client = client.build()?;
    let request = match service {
        Service::Brave => client
            .get(format!("{base}/res/v1/web/search"))
            .query(&[("q", query), ("count", &count.to_string()), ("result_filter", "web"), ("text_decorations", "false")])
            .header("X-Subscription-Token", key.trim()),
        Service::Tavily => client.post(format!("{base}/search")).bearer_auth(key.trim()).json(&json!({"query": query, "max_results": count})),
        Service::Searxng => client.get(format!("{base}/search")).query(&[("q", query), ("format", "json")]),
    };
    let failed = |e: reqwest::Error| {
        if e.is_timeout() {
            anyhow!("{} did not answer within {} s", service.label(), cfg.timeout_secs)
        } else {
            // The URL would only repeat the query.
            anyhow::Error::from(e.without_url()).context(format!("{} can't be reached", service.label()))
        }
    };
    let resp = request.header(ACCEPT, "application/json").send().await.map_err(failed)?;
    let status = resp.status().as_u16();
    let wait = resp.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let body = resp.text().await.map_err(failed)?;
    if !(200..300).contains(&status) {
        bail!(refusal(service, status, wait, &body));
    }
    let v: Value = serde_json::from_str(&body).map_err(|_| anyhow!("{} did not answer with JSON; check its URL", service.label()))?;
    parse(service, &v, count as usize)
}

/// The results in a service's reply.
fn parse(service: Service, v: &Value, count: usize) -> Result<Found> {
    let (list, snippet) = match service {
        // Without any match, Brave leaves `web` out.
        Service::Brave if v["type"] == "search" && v["web"].is_null() => return Ok(Found { hits: Vec::new(), note: None }),
        Service::Brave => (&v["web"]["results"], "description"),
        Service::Tavily | Service::Searxng => (&v["results"], "content"),
    };
    let Some(list) = list.as_array() else { bail!("{} sent a reply without results", service.label()) };
    let text = |x: &Value, max: usize| tidy(x.as_str().unwrap_or(""), max);
    let hits = list
        .iter()
        .filter_map(|r| {
            let url = r["url"].as_str().filter(|u| !u.is_empty())?.to_string();
            Some(Hit { title: text(&r["title"], 200), url, snippet: text(&r[snippet], MAX_SNIPPET) })
        })
        .take(count)
        .collect();
    // SearXNG asks other search engines: [["google", "timeout"], ...]
    let silent: Vec<String> = v["unresponsive_engines"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some(format!("{} ({})", e[0].as_str()?, e[1].as_str().unwrap_or("no answer"))))
        .collect();
    let note = (service == Service::Searxng && !silent.is_empty()).then(|| format!("Search engines that did not answer: {}", silent.join(", ")));
    Ok(Found { hits, note })
}

/// One line of plain text, without the marks around the words that were found.
fn tidy(s: &str, max: usize) -> String {
    static MARKS: OnceLock<Regex> = OnceLock::new();
    let s = MARKS.get_or_init(|| Regex::new(r"(?i)</?(strong|b|em|mark)>").unwrap()).replace_all(s, "");
    let s = unescape(&s).split_whitespace().collect::<Vec<_>>().join(" ");
    match s.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", s[..end].trim_end()),
        None => s,
    }
}

/// What an HTTP error means, for the user and the model.
fn refusal(service: Service, status: u16, wait: Option<u64>, body: &str) -> String {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    // Brave: {"error": {"code", "detail"}}; Tavily: {"detail": {"error"}}, or [{"msg"}] for a bad request.
    let said = [&v["error"]["detail"], &v["detail"]["error"], &v["detail"][0]["msg"], &v["detail"], &v["error"]].into_iter().find_map(Value::as_str);
    let said = said.map(|s| format!(": {}", tidy(s, 300))).unwrap_or_default();
    let code = v["error"]["code"].as_str().unwrap_or("");
    let name = service.label();
    match status {
        403 if service == Service::Searxng => "SearXNG refused (HTTP 403). Its JSON format is probably off: add `json` to `search: formats:` in the server's settings.yml".into(),
        429 if code == "QUOTA_LIMITED" => format!("the searches of your {name} plan are used up (HTTP 429){said}"),
        432 | 433 => format!("the searches of your {name} plan are used up (HTTP {status}){said}"),
        429 => format!("too many searches for {name} (HTTP 429){said}. Try again {}", wait.map(|s| format!("in {s} s")).unwrap_or_else(|| "in a moment".into())),
        // Brave answers a wrong key with 422.
        _ if matches!(status, 401 | 403) || code == "SUBSCRIPTION_TOKEN_INVALID" => format!("{name} refused the key (HTTP {status}){said}. Check it in Settings → Web Search"),
        _ => format!("{name} answered HTTP {status}{said}"),
    }
}

fn render(query: &str, service: Service, found: &Found) -> String {
    let mut out = if found.hits.is_empty() { format!("No results for \"{query}\" ({}).", service.label()) } else { format!("Results for \"{query}\" ({}):", service.label()) };
    for (i, h) in found.hits.iter().enumerate() {
        out.push_str(&format!("\n\n{}. {}\n{}", i + 1, if h.title.is_empty() { &h.url } else { &h.title }, h.url));
        if !h.snippet.is_empty() {
            out.push_str(&format!("\n{}", h.snippet));
        }
    }
    if let Some(n) = &found.note {
        out.push_str(&format!("\n\n{n}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// The whole request, body included.
    async fn read_request(s: &mut TcpStream) -> String {
        let (mut got, mut buf) = (Vec::new(), [0; 4096]);
        loop {
            let n = s.read(&mut buf).await.unwrap();
            got.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&got).to_string();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head.to_lowercase().lines().find_map(|l| l.strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
                if body.len() >= length {
                    return text;
                }
            }
            assert!(n > 0, "the request broke off");
        }
    }

    /// A search with a pretend service that gives one answer: the result, and what it was asked.
    async fn ask(service: Service, answer: &str) -> (Result<Found>, String) {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = config(service, &format!("http://{}", server.local_addr().unwrap()));
        let answer = answer.to_string();
        let request = tokio::spawn(async move {
            let (mut s, _) = server.accept().await.unwrap();
            let request = read_request(&mut s).await;
            s.write_all(answer.as_bytes()).await.unwrap();
            request
        });
        (search(&cfg, "rust & c++").await, request.await.unwrap())
    }

    fn config(service: Service, url: &str) -> SearchConfig {
        let mut cfg = SearchConfig { enabled: true, provider: service, results: 2, ..Default::default() };
        *cfg.account_mut(service) = Account { api_key: Some("test-key".into()), api_key_env: None, base_url: Some(url.into()) };
        cfg
    }

    fn http(status: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
    }

    async fn error(service: Service, status: &str, body: &str) -> String {
        format!("{:#}", ask(service, &http(status, body)).await.0.err().expect("an error"))
    }

    fn hit(title: &str, url: &str, snippet: &str) -> Hit {
        Hit { title: title.into(), url: url.into(), snippet: snippet.into() }
    }

    #[tokio::test]
    async fn brave() {
        let body = json!({"type": "search", "web": {"type": "search", "results": [
            {"title": "Vec<T> &amp; more", "url": "https://a/1", "description": "The <strong>best</strong>\n  it&#x27;s"},
            {"title": "No address"}, {"title": "B", "url": "https://b"}, {"title": "C", "url": "https://c"}]}});
        let (found, request) = ask(Service::Brave, &http("200 OK", &body.to_string())).await;
        assert_eq!(found.unwrap().hits, [hit("Vec<T> & more", "https://a/1", "The best it's"), hit("B", "https://b", "")]);
        assert!(request.starts_with("GET /res/v1/web/search?q=rust+%26+c%2B%2B&count=2&"), "{request}");
        assert!(request.to_lowercase().contains("x-subscription-token: test-key"));

        assert!(ask(Service::Brave, &http("200 OK", r#"{"type":"search"}"#)).await.0.unwrap().hits.is_empty());
        let wrong_key = r#"{"type":"ErrorResponse","error":{"status":422,"code":"SUBSCRIPTION_TOKEN_INVALID","detail":"The provided subscription token is invalid."}}"#;
        let e = error(Service::Brave, "422 Unprocessable Entity", wrong_key).await;
        assert!(e.contains("refused the key (HTTP 422): The provided subscription token is invalid"), "{e}");
        assert!(error(Service::Brave, "429 Too Many Requests", r#"{"error":{"code":"RATE_LIMITED"}}"#).await.contains("too many searches"));
        assert!(error(Service::Brave, "429 Too Many Requests", r#"{"error":{"code":"QUOTA_LIMITED"}}"#).await.contains("used up"));
    }

    #[tokio::test]
    async fn tavily() {
        let body = json!({"query": "x", "results": [{"title": "A", "url": "https://a", "content": "word ".repeat(300), "score": 0.9}], "response_time": 1.2});
        let (found, request) = ask(Service::Tavily, &http("200 OK", &body.to_string())).await;
        let hits = found.unwrap().hits;
        assert_eq!((hits.len(), hits[0].title.as_str()), (1, "A"));
        assert!(hits[0].snippet.ends_with("word…") && hits[0].snippet.chars().count() <= MAX_SNIPPET + 1);
        assert!(request.starts_with("POST /search "), "{request}");
        assert!(request.to_lowercase().contains("authorization: bearer test-key"));
        let sent: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(sent, json!({"query": "rust & c++", "max_results": 2}));

        let e = error(Service::Tavily, "401 Unauthorized", r#"{"detail":{"error":"Unauthorized: missing or invalid API key."}}"#).await;
        assert!(e.contains("Tavily refused the key (HTTP 401): Unauthorized"), "{e}");
        let e = error(Service::Tavily, "429 Too Many Requests\r\nretry-after: 7", r#"{"detail":{"error":"slow down"}}"#).await;
        assert!(e.contains("slow down") && e.contains("in 7 s"), "{e}");
        assert!(error(Service::Tavily, "432 Limit", "{}").await.contains("used up"));
    }

    #[tokio::test]
    async fn searxng() {
        let body = json!({"query": "x", "results": [{"title": "A", "url": "https://a", "content": "text", "engine": "ddg"}], "unresponsive_engines": [["google", "timeout"]]});
        let (found, request) = ask(Service::Searxng, &http("200 OK", &body.to_string())).await;
        let found = found.unwrap();
        assert_eq!(render("x", Service::Searxng, &found), "Results for \"x\" (SearXNG):\n\n1. A\nhttps://a\ntext\n\nSearch engines that did not answer: google (timeout)");
        assert!(request.starts_with("GET /search?q=rust+%26+c%2B%2B&format=json "), "{request}");
        assert!(!request.contains("test-key"));
        assert!(error(Service::Searxng, "403 Forbidden", "<html>").await.contains("settings.yml"));
        assert!(error(Service::Searxng, "429 Too Many Requests", "Too Many Requests").await.contains("too many searches"));
    }

    #[tokio::test]
    async fn odd_answers_are_errors() {
        for s in Service::ALL {
            assert!(error(s, "200 OK", "<html>hello</html>").await.contains("did not answer with JSON"));
            assert!(error(s, "200 OK", r#"{"other": 1}"#).await.contains("without results"));
            assert!(error(s, "500 Oops", "broken").await.contains("HTTP 500"));
        }
        // The key must not follow a redirect to somewhere else.
        assert!(error(Service::Brave, "302 Found\r\nlocation: http://127.0.0.1:1/", "").await.contains("HTTP 302"));
        let gone = config(Service::Brave, "http://127.0.0.1:1");
        let e = format!("{:#}", search(&gone, "secret plans").await.err().unwrap());
        assert!(e.contains("can't be reached") && !e.contains("secret"), "{e}");
    }

    #[tokio::test]
    async fn slow_and_stopped_searches_end() {
        for s in Service::ALL {
            let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let mut cfg = config(s, &format!("http://{}", server.local_addr().unwrap()));
            cfg.timeout_secs = 1;
            let e = search(&cfg, "x").await.err().unwrap().to_string();
            assert!(e.contains("did not answer within 1 s"), "{e}");
            drop(server.accept().await);

            // Stop drops the search; the service sees its connection close.
            cfg.timeout_secs = 60;
            let search = tokio::spawn(async move { search(&cfg, "x").await.is_ok() });
            let (mut conn, _) = server.accept().await.unwrap();
            read_request(&mut conn).await;
            search.abort();
            let end = tokio::time::timeout(Duration::from_secs(5), conn.read(&mut [0; 16])).await.expect("the connection stays open");
            assert!(matches!(end, Ok(0) | Err(_)));
        }
    }

    #[test]
    fn needs_a_key_or_a_server() {
        let mut cfg: SearchConfig = toml::from_str("enabled = true\nprovider = \"tavily\"\n[tavily]\napi_key_env = \"NOESYS_TEST_SEARCH_VAR\"\n[brave]\napi_key = \"k\"").unwrap();
        assert!(!cfg.ready() && cfg.usable().unwrap_err().to_string().contains("NOESYS_TEST_SEARCH_VAR"));
        std::env::set_var("NOESYS_TEST_SEARCH_VAR", "from-env");
        assert!(cfg.ready());
        cfg.tavily.api_key = Some("typed".into());
        assert_eq!(cfg.tavily.key().unwrap(), "typed");
        cfg.enabled = false;
        assert!(!cfg.ready());
        cfg = SearchConfig { enabled: true, provider: Service::Searxng, ..cfg };
        assert!(!cfg.ready());
        cfg.searxng.base_url = Some("http://localhost:8888/search/".into());
        assert!(cfg.ready() && cfg.base_url() == "http://localhost:8888");
    }

    #[test]
    fn offered_only_when_set_up() {
        let has = |cfg: &SearchConfig, sub| super::super::specs(sub, cfg).iter().any(|t| t.name == "WebSearch");
        let cfg = config(Service::Brave, "http://x");
        assert!(has(&cfg, false) && has(&cfg, true));
        assert!(!has(&SearchConfig::default(), false));
    }
}
