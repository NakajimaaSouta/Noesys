//! Model router: resolves aliases to "provider/model", retries transient
//! failures with backoff, then walks the configured fallback chain.

use crate::climb;
use crate::config::Config;
use crate::providers::{Provider, ProviderError};
use crate::spending;
use crate::types::{Completion, Event, OnEvent, Request};
use anyhow::{anyhow, bail, Result};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub struct Router {
    pub providers: BTreeMap<String, Arc<Provider>>,
    pub aliases: BTreeMap<String, String>,
    pub fallbacks: BTreeMap<String, Vec<String>>,
    /// The models that "climb" tries, cheapest first.
    pub climb: Vec<String>,
    /// Prices that were set, in dollars per million tokens (see climb.rs).
    pub prices: BTreeMap<String, climb::Price>,
    pub retries: u32,
}

impl Router {
    pub fn from_config(cfg: &Config) -> Result<Router> {
        let mut providers = BTreeMap::new();
        for (name, pc) in &cfg.providers {
            providers.insert(name.clone(), Arc::new(Provider::new(name, pc.clone())?));
        }
        Ok(Router {
            providers,
            aliases: cfg.aliases.clone(),
            fallbacks: cfg.fallbacks.clone(),
            climb: cfg.climb.models.clone(),
            prices: cfg.prices.clone(),
            retries: cfg.retries,
        })
    }

    /// The models to try one after the other when `spec` is "climb", else nothing.
    pub fn ladder(&self, spec: &str) -> Vec<String> {
        if spec.trim() != climb::NAME || self.aliases.contains_key(climb::NAME) {
            return Vec::new();
        }
        self.climb.iter().filter(|m| m.trim() != climb::NAME && self.canonical(m).is_ok()).cloned().collect()
    }

    /// Expand aliases (recursively, bounded) and normalise to "provider/model".
    pub fn canonical(&self, spec: &str) -> Result<String> {
        let mut s = spec.trim().to_string();
        if s == climb::NAME && !self.aliases.contains_key(climb::NAME) {
            match self.ladder(climb::NAME).into_iter().next() {
                Some(first) => s = first,
                None => bail!("Climb has no models it can use (Settings → Models → Climb)"),
            }
        }
        for _ in 0..8 {
            match self.aliases.get(&s) {
                Some(next) => s = next.clone(),
                None => break,
            }
        }
        let Some((prov, model)) = s.split_once('/') else {
            bail!("model `{s}` must be `provider/model` or an alias (providers: {})", self.provider_names());
        };
        match self.providers.get(prov) {
            None => bail!("unknown provider `{prov}` in `{s}` (providers: {})", self.provider_names()),
            Some(p) if !p.cfg.enabled => bail!("connection `{prov}` is turned off (Settings → Connections)"),
            Some(_) => {}
        }
        if model.is_empty() {
            bail!("empty model id in `{s}`");
        }
        Ok(s)
    }

    fn provider_names(&self) -> String {
        self.providers.keys().cloned().collect::<Vec<_>>().join(", ")
    }

    /// A model of the first enabled connection that advertises one, skipping
    /// `except`. Used when the default model points at a turned-off connection.
    pub fn first_enabled_model(&self, except: Option<&str>) -> Option<String> {
        self.providers
            .iter()
            .filter(|(name, p)| p.cfg.enabled && Some(name.as_str()) != except)
            .find_map(|(name, p)| p.cfg.models.first().map(|m| format!("{name}/{m}")))
    }

    /// Ask the enabled connections for their model lists and return the first
    /// `provider/model` the account can actually use, giving up after `budget`.
    /// For connections that list models live and whose key only covers some of
    /// them (token packages).
    pub async fn first_working_model(&self, budget: Duration) -> Option<String> {
        let deadline = tokio::time::Instant::now() + budget;
        for (name, p) in self.providers.iter().filter(|(_, p)| p.cfg.enabled) {
            let Ok(models) = p.list_models().await else { continue };
            for m in models {
                if tokio::time::Instant::now() >= deadline {
                    return None;
                }
                if p.probe(&m).await.unwrap_or(false) {
                    return Some(format!("{name}/{m}"));
                }
            }
        }
        None
    }

    pub fn route(&self, spec: &str) -> Result<Vec<String>> {
        let primary = self.canonical(spec)?;
        let mut chain = vec![primary.clone()];
        for fb in self.fallbacks.get(&primary).into_iter().flatten() {
            match self.canonical(fb) {
                Ok(c) if !chain.contains(&c) => chain.push(c),
                _ => {}
            }
        }
        Ok(chain)
    }

    pub async fn complete(
        &self,
        spec: &str,
        req: &Request<'_>,
        on: &mut OnEvent<'_>,
        cancel: &AtomicBool,
    ) -> Result<Completion> {
        // Checked before every call, so that a long reply stops here too.
        if let Some(why) = spending::refusal() {
            bail!(why);
        }
        let chain = self.route(spec)?;
        let mut last_err = None;
        // The failed attempt had already streamed part of a reply.
        let mut dirty = false;
        for (i, target) in chain.iter().enumerate() {
            let (prov, model) = target.split_once('/').expect("canonical");
            let provider = self.providers[prov].clone();
            if i > 0 {
                on(Event::Notice(&format!("falling back to {target}")));
            }
            for attempt in 0..=self.retries {
                if cancel.load(Ordering::Relaxed) {
                    bail!("cancelled");
                }
                if std::mem::take(&mut dirty) {
                    on(Event::Restart);
                }
                // Books itself when it is dropped, however the attempt ends.
                let call = spending::Call::new(self, if i == 0 { spec } else { target }, target);
                let mut tap = |e: Event<'_>| {
                    dirty |= matches!(e, Event::Text(_) | Event::Thinking(_));
                    call.begin();
                    on(e)
                };
                // Dropping the request closes the connection, so Stop also works
                // while the server hasn't sent anything yet.
                let result = tokio::select! {
                    r = provider.complete(model, req, &mut tap, cancel) => r,
                    _ = cancelled(cancel) => bail!("cancelled"),
                };
                match result {
                    Ok(c) => {
                        call.answered(&c);
                        return Ok(c);
                    }
                    Err(ProviderError::Cancelled) => bail!("cancelled"),
                    Err(ProviderError::Fatal(m)) => {
                        last_err = Some(anyhow!("{target}: {m}"));
                        break; // next fallback
                    }
                    Err(ProviderError::Retryable(m)) => {
                        last_err = Some(anyhow!("{target}: {m}"));
                        if attempt < self.retries {
                            let wait = Duration::from_millis(1000 * 2u64.pow(attempt));
                            on(Event::Notice(&format!("{target}: {m} - retrying in {}s", wait.as_secs())));
                            tokio::select! {
                                _ = tokio::time::sleep(wait) => {}
                                _ = cancelled(cancel) => bail!("cancelled"),
                            }
                        }
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("no route for {spec}")))
    }
}

async fn cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server that answers its n-th connection with `replies[n]`, then holds
    /// the connection open if the reply is empty and closes it otherwise.
    async fn serve(replies: Vec<&'static str>) -> Router {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = Vec::new();
            for r in replies {
                let (mut s, _) = l.accept().await.unwrap();
                let _ = s.read(&mut [0u8; 65536]).await;
                if r.is_empty() {
                    held.push(s);
                    continue;
                }
                let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 9999\r\n\r\n";
                let _ = s.write_all(format!("{head}{r}").as_bytes()).await;
                let _ = s.shutdown().await;
            }
            std::future::pending::<()>().await
        });
        let cfg: Config = toml::from_str(&format!(
            "model = \"a/m\"\nretries = 1\n[providers.a]\nkind = \"openai\"\nbase_url = \"http://127.0.0.1:{port}/v1\"\n"
        ))
        .unwrap();
        Router::from_config(&cfg).unwrap()
    }

    #[tokio::test]
    async fn stop_works_before_the_server_answers() {
        let r = serve(vec![""]).await;
        let msgs = vec![crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            c.store(true, Ordering::Relaxed);
        });
        let res = tokio::time::timeout(Duration::from_secs(3), r.complete("a/m", &req, &mut |_| {}, &cancel)).await;
        assert!(res.expect("still waiting after Stop").is_err());
    }

    #[tokio::test]
    async fn a_retry_voids_what_was_streamed() {
        let half = "data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n";
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"whole\"}}]}\n\ndata: [DONE]\n\n";
        let r = serve(vec![half, full]).await;
        let msgs = vec![crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let mut shown = String::new();
        let res = r
            .complete("a/m", &req, &mut |e| match e {
                Event::Text(t) => shown.push_str(t),
                Event::Restart => shown.clear(),
                _ => {}
            }, &AtomicBool::new(false))
            .await;
        assert!(res.is_ok(), "{:?}", res.err());
        assert_eq!(shown, "whole");
    }

    #[tokio::test]
    async fn calls_are_booked_to_the_model_that_answered() {
        let half = "data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n";
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"whole\"}}],\"usage\":{\"prompt_tokens\":1000000,\"completion_tokens\":0}}\n\ndata: [DONE]\n\n";
        let mut r = serve(vec![half, full, full]).await;
        r.retries = 0;
        r.fallbacks.insert("a/m".into(), vec!["a/other".into()]);
        r.aliases.insert("cheap".into(), "a/other".into());
        r.prices.insert("a/m".into(), climb::Price { input: 5.0, output: 5.0, cached: None });
        r.prices.insert("cheap".into(), climb::Price { input: 2.0, output: 2.0, cached: None });
        let dir = std::env::temp_dir().join(format!("noesys-test-booked-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let msgs = vec![crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let cancel = AtomicBool::new(false);
        // The first model breaks off, so the other one answers; then it is asked directly.
        spending::scope_in(dir.clone(), "c_1", r.complete("a/m", &req, &mut |_| {}, &cancel)).await.unwrap();
        spending::scope_in(dir.clone(), "c_2", r.complete("a/other", &req, &mut |_| {}, &cancel)).await.unwrap();
        let m = spending::month(&dir, &spending::this_month());
        let seen: Vec<_> = m.models.iter().map(|(k, s)| (k.as_str(), s.calls, s.uncounted, s.usd)).collect();
        assert_eq!(seen, [("a/m", 1, 1, 0.0), ("a/other", 2, 0, 4.0)]);

        // At the limit nothing is asked any more.
        spending::set_limit(&dir, Some(spending::Limit { dollars: 4.0, stop: true })).unwrap();
        let no = spending::scope_in(dir.clone(), "c_1", r.complete("a/m", &req, &mut |_| {}, &cancel)).await;
        assert!(no.unwrap_err().to_string().contains("limit is reached"));
        assert_eq!(spending::month(&dir, &spending::this_month()).total.calls, 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn router() -> Router {
        let cfg: Config = toml::from_str(
            r#"
            model = "fast"
            [aliases]
            fast = "a/small"
            local = "b/default"
            [fallbacks]
            "a/small" = ["local", "a/small", "nope/x"]
            [providers.a]
            kind = "anthropic"
            base_url = "http://127.0.0.1:1"
            [providers.b]
            kind = "openai"
            base_url = "http://127.0.0.1:1/v1"
            "#,
        )
        .unwrap();
        Router::from_config(&cfg).unwrap()
    }

    #[test]
    fn resolves_aliases_and_slashes() {
        let r = router();
        assert_eq!(r.canonical("fast").unwrap(), "a/small");
        assert_eq!(r.canonical("b/org/model:tag").unwrap(), "b/org/model:tag");
        assert!(r.canonical("unknown/m").is_err());
        assert!(r.canonical("noslash").is_err());
    }

    #[test]
    fn fallback_chain_dedups_and_skips_invalid() {
        let r = router();
        assert_eq!(r.route("fast").unwrap(), vec!["a/small", "b/default"]);
    }

    #[test]
    fn first_enabled_model_skips_turned_off_connections() {
        let cfg: Config = toml::from_str(
            r#"
            model = "a/small"
            [providers.a]
            kind = "openai"
            base_url = "http://127.0.0.1:1/v1"
            [providers.b]
            kind = "openai"
            base_url = "http://127.0.0.1:1/v1"
            models = ["mid"]
            [providers.c]
            kind = "openai"
            base_url = "http://127.0.0.1:1/v1"
            models = ["big"]
            enabled = false
            "#,
        )
        .unwrap();
        let r = Router::from_config(&cfg).unwrap();
        // `a` advertises nothing, `c` is off.
        assert_eq!(r.first_enabled_model(None).as_deref(), Some("b/mid"));
        assert_eq!(r.first_enabled_model(Some("b")), None);
    }

    #[tokio::test]
    async fn unreachable_provider_falls_back_then_errors() {
        let r = router();
        let msgs = vec![crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let mut notices = Vec::new();
        let cancel = AtomicBool::new(false);
        let res = Router { retries: 0, ..r }
            .complete("fast", &req, &mut |e| {
                if let Event::Notice(n) = e {
                    notices.push(n.to_string())
                }
            }, &cancel)
            .await;
        assert!(res.is_err());
        assert!(notices.iter().any(|n| n.contains("falling back to b/default")));
    }
}
