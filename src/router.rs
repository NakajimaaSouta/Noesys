//! Model router: resolves aliases to "provider/model", retries transient failures with
//! backoff, and goes on with the next model in line when one has nothing left to give.

use crate::climb;
use crate::config::Config;
use crate::providers::refusal::{brief, fewer_tokens};
use crate::providers::{Provider, ProviderError, Why};
use crate::rests::Rests;
use crate::spending;
use crate::types::{Completion, Event, OnEvent, Request};
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::fmt;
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
    /// Models that have nothing to give for now.
    pub rests: Arc<Rests>,
}

struct Candidate {
    /// As it was given: perhaps an alias, with a price of its own.
    spec: String,
    /// What that stands for: "provider/model".
    target: String,
    /// The longest reply to ask it for, in tokens.
    reply: u32,
    /// A longer conversation is too much for it.
    room: u64,
    /// The request doesn't suit it: it isn't asked again for this reply.
    refused: Option<ProviderError>,
}

/// Can the caller change the request so that the model takes it? Then its refusal ends
/// the call, and the others aren't asked. Is given whether it is the first choice, its
/// name and what it said.
pub type Fixable = Box<dyn Fn(bool, &str, &str) -> bool + Send + Sync>;

/// The models that may give a reply, the first choice in front, and what was learnt
/// about them on the way. One of these serves all steps of a reply.
pub struct Lineup {
    models: Vec<Candidate>,
    /// Wait for a limit that ends soon rather than give up.
    pub patient: bool,
    /// The conversation's size in tokens, as far as known.
    pub size: u64,
    /// It can't be made shorter: ask also those who have no room for it.
    pub regardless: bool,
    pub fixable: Fixable,
    /// Better choices that can't be used at all, and why.
    unusable: Vec<String>,
    /// Who gives the reply right now, as far as the user knows.
    at_work: usize,
    /// Whose absence the user has been told about.
    explained: Vec<usize>,
}

impl Lineup {
    /// `specs`: the first choice, then those that stand in for it. Models set in
    /// `[fallbacks]` follow the one they are set for. Fails when none can be used.
    pub fn new<'a>(router: &Router, cfg: &Config, specs: impl IntoIterator<Item = &'a str>) -> Result<Lineup> {
        let mut models: Vec<Candidate> = Vec::new();
        let mut unusable = Vec::new();
        for spec in specs {
            let chain = match router.route(spec) {
                Ok(chain) => chain,
                Err(e) => {
                    if models.is_empty() {
                        unusable.push(format!("{spec}: {e}"));
                    }
                    continue;
                }
            };
            for (n, target) in chain.into_iter().enumerate() {
                if models.iter().all(|m| m.target != target) {
                    let spec = if n == 0 { spec.to_string() } else { target.clone() };
                    models.push(Candidate { reply: cfg.max_tokens_for(&spec), room: cfg.compact_at(&spec), spec, target, refused: None });
                }
            }
        }
        if models.is_empty() {
            // Whatever stands in for the first choice, that is what the user asked for.
            bail!("{}", unusable.into_iter().next().unwrap_or_else(|| "no model was given".into()));
        }
        Ok(Lineup { unusable, patient: true, ..Lineup::of(models) })
    }

    fn of(models: Vec<Candidate>) -> Lineup {
        Lineup {
            models,
            patient: false,
            size: 0,
            regardless: false,
            fixable: Box::new(|_, _, _| false),
            unusable: Vec::new(),
            at_work: 0,
            explained: Vec::new(),
        }
    }

    /// The request is another one now, so whoever refused the last one may take it.
    pub fn changed(&mut self) {
        self.models.iter_mut().for_each(|m| m.refused = None);
    }

    pub fn models(&self) -> impl Iterator<Item = &str> {
        self.models.iter().map(|m| m.target.as_str())
    }

    /// Was one of them not even asked, because the conversation seems too long for it?
    pub fn passed_over(&self, answer: &NoAnswer) -> bool {
        let unasked = |target: &str| self.models.iter().any(|m| m.target == target && m.refused.is_none());
        answer.0.iter().any(|(target, e)| matches!(e, ProviderError::TooLong(_)) && unasked(target))
    }
}

/// No model gave an answer: what each of them said, in line.
#[derive(Debug)]
pub struct NoAnswer(pub Vec<(String, ProviderError)>);

impl NoAnswer {
    /// Would a shorter conversation help?
    pub fn too_long(&self) -> bool {
        self.0.iter().any(|(_, e)| matches!(e, ProviderError::TooLong(_)))
    }

    /// Did one of them only lack credit, or was at its limit? Then another one could have
    /// gone on.
    pub fn spent(&self) -> bool {
        self.0.iter().any(|(_, e)| matches!(e, ProviderError::Spent { .. }))
    }

    /// All that was said, in full.
    pub fn words(&self) -> String {
        self.0.iter().map(|(_, e)| e.to_string()).collect::<Vec<_>>().join("\n")
    }
}

impl fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let alone = self.0.len() == 1;
        if !alone {
            write!(f, "no model could answer:")?;
        }
        for (target, e) in &self.0 {
            f.write_str(if alone { "" } else { "\n- " })?;
            match e {
                ProviderError::Spent { why, message, .. } => write!(f, "{target} {}: {}", why.said(), brief(message))?,
                e if alone => write!(f, "{target}: {e}")?,
                e => write!(f, "{target}: {}", brief(&e.to_string()))?,
            }
        }
        Ok(())
    }
}

impl std::error::Error for NoAnswer {}

/// For less than this, the first choice is worth waiting for although others could go on.
const SHORT_WAIT: Duration = Duration::from_secs(10);
/// How long to wait for a limit to end when nobody else is left, at one time and in all.
const LONG_WAIT: Duration = Duration::from_secs(2 * 60);
const ALL_WAITS: Duration = Duration::from_secs(5 * 60);

/// "45s", "12 min", "3 h"
fn span(d: Duration) -> String {
    match d.as_secs_f64().ceil() as u64 {
        s @ 0..=99 => format!("{s}s"),
        s @ 100..=5999 => format!("{} min", s.div_ceil(60)),
        s => format!("{} h", s.div_ceil(3600)),
    }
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
            rests: Arc::default(),
        })
    }

    /// Take over what `old` has learnt about connections that are still the same. One that
    /// was changed, with a new key for example, gets a new chance.
    pub fn inherit(&mut self, old: &Router) {
        for (name, p) in &mut self.providers {
            if let Some(same) = old.providers.get(name).filter(|o| o.cfg == p.cfg) {
                *p = same.clone();
            }
        }
        self.rests = old.rests.clone();
        let of = |r: &Router, target: &str| r.providers.get(target.split('/').next()?).cloned();
        self.rests.keep(|target| matches!((of(old, target), of(self, target)), (Some(a), Some(b)) if Arc::ptr_eq(&a, &b)));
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

    /// Who takes the place of a default model that can't be used: a model that the user
    /// has chosen as a backup, else what the connections offer.
    pub async fn instead(&self, backups: &[String], budget: Duration) -> Option<String> {
        if let Some(m) = backups.iter().find(|m| m.trim() != climb::NAME && self.canonical(m).is_ok()) {
            return Some(m.clone());
        }
        match self.first_enabled_model(None) {
            Some(m) => Some(m),
            None => self.first_working_model(budget).await,
        }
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

    /// Ask `spec` once, or a model that is set in `[fallbacks]` to stand in for it.
    pub async fn complete(&self, spec: &str, req: &Request<'_>, on: &mut OnEvent<'_>, cancel: &AtomicBool) -> Result<Completion> {
        let models = self.route(spec)?.into_iter().enumerate().map(|(n, target)| {
            let spec = if n == 0 { spec.to_string() } else { target.clone() };
            Candidate { spec, target, reply: u32::MAX, room: u64::MAX, refused: None }
        });
        self.ask(&mut Lineup::of(models.collect()), req, on, cancel).await
    }

    /// Ask the models of `line` for the next step of a reply until one of them gives it.
    /// One that has nothing left to give rests from then on, so the steps that follow
    /// don't stumble over it again. Fails with `NoAnswer` when nobody is left.
    pub async fn ask(&self, line: &mut Lineup, req: &Request<'_>, on: &mut OnEvent<'_>, cancel: &AtomicBool) -> Result<Completion> {
        // Checked before every call, so that a long reply stops here too.
        if let Some(why) = spending::refusal() {
            bail!(why);
        }
        if !line.unusable.is_empty() {
            let why = std::mem::take(&mut line.unusable).join(", ");
            on(Event::Notice(&format!("{why} - falling back to {}", line.models[0].target)));
        }
        let mut said: Vec<(usize, ProviderError)> = Vec::new();
        let mut waited = Duration::ZERO;
        // A failed attempt had already streamed part of a reply.
        let mut dirty = false;
        loop {
            let mut tries = self.retries;
            let i = match (self.choose(line, &said), self.soonest(line)) {
                (Some(i), _) => i,
                (None, Some((i, rest))) if line.patient && rest <= LONG_WAIT && waited + rest <= ALL_WAITS => {
                    let why = self.reasons(line, i, &said).unwrap_or_else(|| format!("{} is at its limit", line.models[i].target));
                    on(Event::Notice(&format!("{why} - going on with {} in {}", line.models[i].target, span(rest))));
                    // A little more, for a clock that is ahead of the server's.
                    pause(rest + Duration::from_millis(250), cancel).await?;
                    waited += rest;
                    said.retain(|(j, _)| *j != i);
                    line.explained.retain(|j| *j != i);
                    line.at_work = i;
                    continue;
                }
                // Whoever still rests may have been topped up meanwhile: ask before giving up.
                (None, _) => match (0..line.models.len()).find(|i| line.models[*i].refused.is_none() && said.iter().all(|(j, _)| j != i)) {
                    Some(i) => {
                        tries = if line.models.len() == 1 { tries } else { 0 };
                        i
                    }
                    None => return Err(self.no_answer(line, said).into()),
                },
            };
            let m = &line.models[i];
            if i > 0 && line.size > m.room && !line.regardless {
                // The caller can make the conversation shorter, and ask again.
                let why = format!("the conversation is too long for it (about {} of {} tokens)", line.size, m.room);
                said.push((i, ProviderError::TooLong(why)));
                return Err(self.no_answer(line, said).into());
            }
            if i != line.at_work {
                let why = self.reasons(line, i, &said).map(|w| w + " - ").unwrap_or_default();
                let how = if i < line.at_work { "going back to" } else { "falling back to" };
                on(Event::Notice(&format!("{why}{how} {}", line.models[i].target)));
                line.at_work = i;
            }
            match self.ask_one(line, i, tries, req, on, cancel, &mut dirty).await {
                Ok(c) => {
                    // Should it, or one behind it, fail later on, that is news again.
                    line.explained.retain(|j| *j < i);
                    return Ok(c);
                }
                Err(ProviderError::Cancelled) => bail!("cancelled"),
                Err(ProviderError::Fatal(m)) if (line.fixable)(i == 0, &line.models[i].target, &m) => {
                    return Err(NoAnswer(vec![(line.models[i].target.clone(), ProviderError::Fatal(m))]).into());
                }
                Err(e) => said.push((i, e)),
            }
        }
    }

    /// Ask one model, again too as long as that makes sense, and remember what it says
    /// about itself.
    #[allow(clippy::too_many_arguments)]
    async fn ask_one(
        &self,
        line: &mut Lineup,
        i: usize,
        mut tries: u32,
        req: &Request<'_>,
        on: &mut OnEvent<'_>,
        cancel: &AtomicBool,
        dirty: &mut bool,
    ) -> Result<Completion, ProviderError> {
        let Candidate { spec, target, reply, .. } = &line.models[i];
        let (prov, model) = target.split_once('/').expect("canonical");
        let provider = self.providers[prov].clone();
        let mut backoff = Duration::from_secs(1);
        let mut shortened = 0;
        let error = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(ProviderError::Cancelled);
            }
            if std::mem::take(dirty) {
                on(Event::Restart);
            }
            let longest = self.rests.longest_reply(target).unwrap_or(u32::MAX);
            let max_tokens = req.max_tokens.min(*reply).min(longest);
            let mut params = req.params.cloned();
            // The length the user set goes first, but not past what the model accepts.
            let own = params.as_mut().and_then(|p| p.max_tokens.as_mut());
            let asked = own.map(|n| {
                *n = longest.min(*n);
                *n
            });
            let own = Request { max_tokens, params: params.as_ref(), ..*req };
            // Books itself when it is dropped, however the attempt ends.
            let call = spending::Call::new(self, spec, target);
            let mut tap = |e: Event<'_>| {
                // Claude's newest models send empty pieces while they think.
                *dirty |= matches!(e, Event::Text(t) | Event::Thinking(t) if !t.is_empty());
                call.begin();
                on(e)
            };
            // Dropping the request closes the connection, so Stop also works
            // while the server hasn't sent anything yet.
            let result = tokio::select! {
                r = provider.complete(model, &own, &mut tap, cancel) => r,
                _ = cancelled(cancel) => return Err(ProviderError::Cancelled),
            };
            let e = match result {
                Ok(c) => {
                    call.answered(&c);
                    self.rests.answered(target);
                    return Ok(c);
                }
                Err(e) => e,
            };
            drop(call);
            if let Some(n) = fewer_tokens(&e.to_string(), asked.unwrap_or(max_tokens)).filter(|_| shortened < 3) {
                self.rests.accepts_only(target, n);
                shortened += 1;
                continue;
            }
            let wait = match &e {
                ProviderError::Retryable(_) | ProviderError::Spent { why: Why::Limit, wait: None, .. } => backoff,
                ProviderError::Spent { why: Why::Limit, wait: Some(w), .. } if *w <= SHORT_WAIT => backoff.max(*w + Duration::from_millis(250)),
                _ => break e,
            };
            if tries == 0 {
                break e;
            }
            tries -= 1;
            on(Event::Notice(&format!("{target}: {} - retrying in {}", brief(&e.to_string()), span(wait))));
            if pause(wait, cancel).await.is_err() {
                return Err(ProviderError::Cancelled);
            }
            backoff *= 2;
        };
        match &error {
            ProviderError::Fatal(_) | ProviderError::TooLong(_) => line.models[i].refused = Some(error.clone()),
            ProviderError::Retryable(m) => {
                self.rests.add(target, Why::Down, brief(m), None);
            }
            ProviderError::Spent { why, message, wait } => {
                self.rests.add(target, *why, brief(message), *wait);
            }
            ProviderError::Cancelled => {}
        }
        Err(error)
    }

    /// Who is asked next. For the first choice the conversation is summarised when it gets
    /// too long; of those that stand in, rather take one that has room for all of it.
    fn choose(&self, line: &Lineup, said: &[(usize, ProviderError)]) -> Option<usize> {
        let mut free = (0..line.models.len()).filter(|i| {
            let m = &line.models[*i];
            m.refused.is_none() && said.iter().all(|(j, _)| j != i) && self.rests.of(&m.target).is_none()
        });
        let first = free.next()?;
        let room = |i: &usize| line.size <= line.models[*i].room;
        if first == 0 || room(&first) {
            return Some(first);
        }
        free.find(room).or(Some(first))
    }

    /// The model that would be asked now. Its context decides when to summarise.
    pub fn next<'a>(&self, line: &'a Lineup) -> &'a str {
        &line.models[self.choose(line, &[]).unwrap_or(0)].spec
    }

    /// The model whose limit ends first, and how long that takes.
    fn soonest(&self, line: &Lineup) -> Option<(usize, Duration)> {
        let limited = |(i, m): (usize, &Candidate)| {
            let rest = self.rests.of(&m.target).filter(|r| r.why == Why::Limit && m.refused.is_none())?;
            Some((i, rest.left()))
        };
        line.models.iter().enumerate().filter_map(limited).min_by_key(|(_, left)| *left)
    }

    /// Why the models before `i` don't answer, and the one that did so far: what the user
    /// hasn't been told yet.
    fn reasons(&self, line: &mut Lineup, i: usize, said: &[(usize, ProviderError)]) -> Option<String> {
        let mut why = Vec::new();
        for (j, m) in line.models.iter().enumerate() {
            if j == i && !why.is_empty() || !(j <= i || j == line.at_work) || line.explained.contains(&j) {
                continue;
            }
            let now = said.iter().any(|(k, _)| *k == j);
            let text = match (&m.refused, self.rests.of(&m.target)) {
                (Some(e), _) => format!("{}: {}", m.target, brief(&e.to_string())),
                (None, Some(r)) if now && !r.said.is_empty() => format!("{} {} ({})", m.target, r.why.said(), r.said),
                (None, Some(r)) => format!("{} {}", m.target, r.why.said()),
                (None, None) if j != i && line.size > m.room => format!("{} has no room for this conversation", m.target),
                (None, None) => continue,
            };
            why.push(text);
            line.explained.push(j);
        }
        (!why.is_empty()).then(|| why.join(", "))
    }

    fn no_answer(&self, line: &Lineup, mut said: Vec<(usize, ProviderError)>) -> NoAnswer {
        // Those that refused an earlier step of this reply weren't asked again.
        for (i, m) in line.models.iter().enumerate() {
            if let Some(e) = m.refused.as_ref().filter(|_| said.iter().all(|(j, _)| *j != i)) {
                said.push((i, e.clone()));
            }
        }
        said.sort_by_key(|(i, _)| *i);
        NoAnswer(said.into_iter().map(|(i, e)| (line.models[i].target.clone(), e)).collect())
    }
}

/// Wait, unless the user stops it.
async fn pause(time: Duration, cancel: &AtomicBool) -> Result<()> {
    tokio::select! {
        _ = tokio::time::sleep(time) => Ok(()),
        _ = cancelled(cancel) => bail!("cancelled"),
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
    async fn thinking_without_a_word_was_not_shown() {
        // Claude's newest models send empty pieces until they have thought.
        let think = r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#;
        let silent = r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}"#;
        let end = r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}"#;
        let (url, _) = crate::providers::testing::serve(vec![stream(&[think, silent]), stream(&[think, silent, end])]).await;
        let cfg = format!("model = \"a/m\"\nretries = 1\n[providers.a]\nkind = \"anthropic\"\nbase_url = \"{url}\"\n");
        let r = Router::from_config(&toml::from_str(&cfg).unwrap()).unwrap();
        let msgs = [crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let mut voided = false;
        r.complete("a/m", &req, &mut |e| voided |= matches!(e, Event::Restart), &AtomicBool::new(false)).await.unwrap();
        assert!(!voided, "the gateway ends a reply there, as its client can't take anything back");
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

    use crate::providers::testing::{play, refuse, stream};
    use serde_json::Value;
    use std::sync::Mutex;

    fn done() -> String {
        stream(&[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#])
    }

    /// Models x, y and z of the connection `a`. `say` makes the reply from the name and
    /// the request; also returns the names of those that were asked.
    async fn models(mut say: impl FnMut(&str, &Value) -> String + Send + 'static) -> (Router, Config, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let log = asked.clone();
        let (url, _) = play(move |request| {
            let body: Value = serde_json::from_str(request.split_once("\r\n\r\n")?.1).ok()?;
            let model = body["model"].as_str()?.to_string();
            log.lock().unwrap().push(model.clone());
            Some(say(&model, &body))
        })
        .await;
        let cfg: Config = toml::from_str(&format!(
            "model = \"a/x\"\nretries = 0\n[context_windows]\n\"a/z\" = 4000\n[providers.a]\nkind = \"openai\"\nbase_url = \"{url}\"\n"
        ))
        .unwrap();
        (Router::from_config(&cfg).unwrap(), cfg, asked)
    }

    /// Ask for one step of a reply. Returns the error and the notices.
    async fn step(r: &Router, line: &mut Lineup) -> (Option<anyhow::Error>, Vec<String>) {
        let msgs = [crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 32_000, params: None, cache: false };
        let mut notices = Vec::new();
        let mut on = |e: Event<'_>| {
            if let Event::Notice(n) = e {
                notices.push(n.to_string());
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(10), r.ask(line, &req, &mut on, &AtomicBool::new(false))).await;
        (result.expect("still waiting").err(), notices)
    }

    #[tokio::test]
    async fn a_reply_goes_on_when_the_credit_is_gone() {
        let (r, cfg, asked) = models(|model, _| if model == "x" { refuse(402, "", "Insufficient Balance") } else { done() }).await;
        let mut line = Lineup::new(&r, &cfg, ["a/x", "a/y"]).unwrap();
        let (e, notices) = step(&r, &mut line).await;
        assert!(e.is_none(), "{e:?}");
        assert_eq!(notices, ["a/x is out of credit (Insufficient Balance) - falling back to a/y"]);
        // The steps after it, and other replies, don't ask it again.
        assert!(step(&r, &mut line).await.1.is_empty(), "said once is enough");
        let (_, notices) = step(&r, &mut Lineup::new(&r, &cfg, ["a/x", "a/y"]).unwrap()).await;
        assert_eq!(notices, ["a/x is out of credit - falling back to a/y"]);
        assert_eq!(*asked.lock().unwrap(), ["x", "y", "y", "y"]);
        // Nor does what goes through the gateway, which has `[fallbacks]` only.
        let msgs = [crate::types::Message::user_text("hi")];
        let req = Request { system: "", messages: &msgs, tools: &[], max_tokens: 16, params: None, cache: false };
        let alone = r.complete("a/x", &req, &mut |_| {}, &AtomicBool::new(false)).await.unwrap_err();
        assert_eq!(alone.to_string(), "a/x is out of credit: Insufficient Balance", "but nobody else is left there, so it is asked");
        assert_eq!(asked.lock().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn a_topped_up_model_comes_back() {
        let mut credit = false;
        let (r, cfg, asked) = models(move |model, _| match model {
            "x" if !std::mem::replace(&mut credit, true) => refuse(402, "", "no credits"),
            _ => done(),
        })
        .await;
        let mut line = Lineup::new(&r, &cfg, ["a/x", "a/y"]).unwrap();
        step(&r, &mut line).await;
        r.rests.wake(Some("a/x"));
        assert_eq!(step(&r, &mut line).await.1, ["going back to a/x"]);
        assert_eq!(*asked.lock().unwrap(), ["x", "y", "x"]);
        assert!(r.rests.of("a/x").is_none());
    }

    #[tokio::test]
    async fn a_limit_that_ends_soon_is_waited_for() {
        let limited = |wait: &str| refuse(429, wait, "Rate limit reached");
        let mut times = 0;
        let (mut r, cfg, asked) = models(move |model, _| {
            times += 1;
            match (model, times) {
                ("x", 1) => limited("retry-after: 0\r\n"),
                ("y", _) => limited("retry-after: 3600\r\n"),
                _ => done(),
            }
        })
        .await;
        // Shorter than changing models is worth.
        r.retries = 1;
        let (e, notices) = step(&r, &mut Lineup::new(&r, &cfg, ["a/x", "a/z"]).unwrap()).await;
        assert!(e.is_none() && notices.len() == 1 && notices[0].contains("Rate limit reached - retrying"), "{notices:?}");
        // Nobody else is left: wait for the one whose limit ends first.
        r.rests.add("a/x", Why::Limit, String::new(), Some(Duration::from_millis(300)));
        let mut line = Lineup::new(&r, &cfg, ["a/x", "a/y"]).unwrap();
        let (e, notices) = step(&r, &mut line).await;
        assert!(e.is_none(), "{e:?}");
        assert_eq!(notices.len(), 2, "{notices:?}");
        assert!(notices[0].ends_with("falling back to a/y") && notices[1].contains("a/y is at its limit") && notices[1].ends_with("going on with a/x in 1s"), "{notices:?}");
        // Not for an hour, and not for a program that does its own waiting.
        r.rests.add("a/x", Why::Limit, String::new(), Some(Duration::from_secs(60)));
        line.patient = false;
        assert!(step(&r, &mut line).await.0.is_none(), "who rests is asked before giving up");
        let (e, _) = step(&r, &mut Lineup::new(&r, &cfg, ["a/y"]).unwrap()).await;
        assert_eq!(e.unwrap().to_string(), "a/y is at its limit: Rate limit reached");
        assert_eq!(asked.lock().unwrap().join(""), "xxyxxy");
    }

    #[tokio::test]
    async fn whom_the_request_does_not_suit_is_left_out_of_the_reply() {
        let (r, cfg, asked) = models(|model, _| if model == "x" { refuse(400, "", "x does not support tools") } else { done() }).await;
        let mut line = Lineup::new(&r, &cfg, ["a/x", "a/y"]).unwrap();
        assert_eq!(step(&r, &mut line).await.1, ["a/x: x does not support tools - falling back to a/y"]);
        step(&r, &mut line).await;
        assert_eq!(*asked.lock().unwrap(), ["x", "y", "y"]);
        // Another request may suit it.
        line.changed();
        step(&r, &mut line).await;
        assert_eq!(asked.lock().unwrap()[3..], ["x", "y"]);
        assert!(r.rests.of("a/x").is_none(), "other chats may well use it");
    }

    #[tokio::test]
    async fn a_conversation_goes_to_a_stand_in_with_room() {
        let (r, cfg, asked) = models(|model, _| if model == "z" { done() } else { refuse(402, "", "Insufficient Balance") }).await;
        // z holds 4000 tokens, less those of its reply.
        let mut line = Lineup::new(&r, &cfg, ["a/x", "a/z", "a/y"]).unwrap();
        line.size = 3500;
        let (e, _) = step(&r, &mut line).await;
        let e = e.unwrap();
        assert!(e.downcast_ref::<NoAnswer>().is_some_and(|e| e.too_long() && e.spent()), "{e}");
        assert!(e.to_string().starts_with("no model could answer:\n- a/x is out of credit: Insufficient Balance\n- a/z: the conversation is too long for it"), "{e}");
        assert_eq!(*asked.lock().unwrap(), ["x", "y"], "z would only see a part of it");
        assert!(line.passed_over(e.downcast_ref().unwrap()));
        assert_eq!(r.next(&line), "a/z", "so this is the one to summarise for");
        // Shorter now, or it can't be helped.
        line.size = 100;
        assert!(step(&r, &mut line).await.0.is_none());
        (line.size, line.regardless) = (3500, true);
        assert!(step(&r, &mut line).await.0.is_none());
        assert_eq!(asked.lock().unwrap()[2..], ["z", "z"]);
    }

    #[tokio::test]
    async fn a_model_that_writes_shorter_replies_is_asked_for_those() {
        let (r, cfg, asked) = models(|_, body| if body["max_tokens"] == 8192 { done() } else { refuse(400, "", "the valid range of max_tokens is [1, 8192]") }).await;
        for _ in 0..2 {
            assert!(step(&r, &mut Lineup::new(&r, &cfg, ["a/x"]).unwrap()).await.0.is_none());
        }
        assert_eq!(asked.lock().unwrap().len(), 3, "the second time it is known");
    }

    #[test]
    fn a_choice_that_cannot_be_used_is_no_reason_to_stop() {
        let r = router();
        let cfg: Config = toml::from_str("model = \"fast\"").unwrap();
        let line = |specs: &[&'static str]| Lineup::new(&r, &cfg, specs.iter().copied());
        assert_eq!(line(&["gone/m", "fast", "b/x"]).unwrap().models().collect::<Vec<_>>(), ["a/small", "b/default", "b/x"]);
        assert_eq!(line(&["gone/m", "fast"]).unwrap().unusable.len(), 1);
        assert!(line(&["gone/m"]).err().unwrap().to_string().contains("unknown provider `gone`"));
        assert_eq!([45, 100, 3600, 7000].map(|s| span(Duration::from_secs(s))), ["45s", "2 min", "60 min", "2 h"]);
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
