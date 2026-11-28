//! Types and credential resolution for web search.
use meh_config::credentials::CredentialStore;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearchProvider {
    RustXng,
    Tavily,
    Brave,
    Exa,
    SearXng,
    DuckDuckGo,
}
impl WebSearchProvider {
    pub const ALL: [Self; 6] = [
        Self::RustXng,
        Self::Tavily,
        Self::Brave,
        Self::Exa,
        Self::SearXng,
        Self::DuckDuckGo,
    ];
    pub fn id(self) -> &'static str {
        match self {
            Self::RustXng => "rustxng",
            Self::Tavily => "tavily",
            Self::Brave => "brave",
            Self::Exa => "exa",
            Self::SearXng => "searxng",
            Self::DuckDuckGo => "duckduckgo",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == s)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebSearchRequest {
    pub query: String,
    pub max_results: Option<usize>,
    pub provider: Option<String>,
    pub language: Option<String>,
    pub time_range: Option<String>,
    pub engines: Vec<String>,
    pub include_domains: Vec<String>,
    pub exclude_domains: Vec<String>,
    pub include_raw_content: Option<bool>,
}
impl WebSearchRequest {
    pub fn from_tool_args(value: &serde_json::Value) -> Result<Self, String> {
        let request: Self = serde_json::from_value(value.clone()).map_err(|e| e.to_string())?;
        if request.query.trim().is_empty() {
            return Err("query must not be empty".into());
        }
        if request
            .time_range
            .as_deref()
            .is_some_and(|v| !["day", "week", "month", "year"].contains(&v))
        {
            return Err("invalid time_range".into());
        }
        Ok(request)
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub raw_content: Option<String>,
    pub engine: Option<String>,
    pub published_date: Option<String>,
    pub score: Option<f64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AttemptStatus {
    Ok,
    Skipped,
    Failed,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchAttempt {
    pub provider: String,
    pub status: AttemptStatus,
    pub detail: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchResponse {
    pub query: String,
    pub provider_used: String,
    pub results: Vec<WebSearchResult>,
    pub answer: Option<String>,
    pub attempted: Vec<WebSearchAttempt>,
    pub unresponsive_engines: Vec<String>,
    pub suspended_engines: Vec<String>,
}
impl WebSearchResponse {
    pub fn to_text(&self) -> String {
        use std::fmt::Write;
        let mut out = format!("Search results from {}:\n", self.provider_used);
        if let Some(answer) = &self.answer {
            let _ = writeln!(out, "{answer}");
        }
        for (i, result) in self.results.iter().enumerate() {
            let _ = writeln!(
                out,
                "{}. {}\n{}\n{}",
                i + 1,
                result.title,
                result.url,
                result.snippet
            );
            if let Some(engine) = &result.engine {
                let _ = writeln!(out, "Engine: {engine}");
            }
            if let Some(date) = &result.published_date {
                let _ = writeln!(out, "Date: {date}");
            }
            if let Some(raw) = result.raw_content.as_deref().filter(|r| !r.is_empty()) {
                let excerpt: String = raw.chars().take(2000).collect();
                let more = if raw.chars().count() > 2000 {
                    "…"
                } else {
                    ""
                };
                let _ = writeln!(out, "Content:\n{excerpt}{more}");
            }
        }
        for attempt in &self.attempted {
            if !matches!(attempt.status, AttemptStatus::Ok) {
                let _ = writeln!(
                    out,
                    "{}: {:?}: {}",
                    attempt.provider,
                    attempt.status,
                    attempt.detail.as_deref().unwrap_or("")
                );
            }
        }
        out
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebSearchError {
    pub message: String,
    pub attempted: Vec<WebSearchAttempt>,
}
impl std::fmt::Display for WebSearchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for WebSearchError {}
#[derive(Clone, Default)]
pub struct WebSearchKeys {
    pub rustxng: Option<String>,
    pub tavily: Option<String>,
    pub brave: Option<String>,
    pub exa: Option<String>,
}
impl std::fmt::Debug for WebSearchKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown = |v: &Option<String>| v.as_ref().map(|_| "<set>");
        f.debug_struct("WebSearchKeys")
            .field("rustxng", &shown(&self.rustxng))
            .field("tavily", &shown(&self.tavily))
            .field("brave", &shown(&self.brave))
            .field("exa", &shown(&self.exa))
            .finish()
    }
}
impl WebSearchKeys {
    pub fn resolve(store: Option<&dyn CredentialStore>) -> Self {
        Self::resolve_with(store, &|key| std::env::var(key).ok())
    }
    pub fn resolve_with(
        store: Option<&dyn CredentialStore>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let get = |provider: &str, variable: &str| {
            let nonempty = |value: String| {
                if value.trim().is_empty() {
                    None
                } else {
                    Some(value)
                }
            };
            store
                .and_then(|s| {
                    s.get_secret(&meh_config::web_search_credential_key(provider))
                        .ok()
                        .flatten()
                })
                .and_then(nonempty)
                .or_else(|| env(variable).and_then(nonempty))
        };
        Self {
            rustxng: get("rustxng", "RUSTXNG_AUTH_TOKEN"),
            tavily: get("tavily", "TAVILY_API_KEY"),
            brave: get("brave", "BRAVE_API_KEY"),
            exa: get("exa", "EXA_API_KEY"),
        }
    }
    pub fn values(&self) -> Vec<&str> {
        [&self.rustxng, &self.tavily, &self.brave, &self.exa]
            .into_iter()
            .filter_map(|s| s.as_deref().filter(|s| !s.is_empty()))
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct WebSearchEndpoints {
    pub tavily: String,
    pub brave: String,
    pub exa: String,
    pub duckduckgo_html: String,
    pub duckduckgo_api: String,
}
impl Default for WebSearchEndpoints {
    fn default() -> Self {
        Self {
            tavily: "https://api.tavily.com/search".into(),
            brave: "https://api.search.brave.com/res/v1/web/search".into(),
            exa: "https://api.exa.ai/search".into(),
            duckduckgo_html: "https://html.duckduckgo.com/html/".into(),
            duckduckgo_api: "https://api.duckduckgo.com/".into(),
        }
    }
}
pub fn redact_keys(text: &str, keys: &WebSearchKeys) -> String {
    keys.values()
        .into_iter()
        .fold(text.to_owned(), |s, key| s.replace(key, "[REDACTED]"))
}
/// Resolve keys (credential store, then env) and run one search with `config`.
pub fn search_with_store(
    config: &meh_config::WebSearchConfig,
    store: Option<&dyn CredentialStore>,
    request: &WebSearchRequest,
) -> Result<WebSearchResponse, WebSearchError> {
    WebSearchClient::new(config.clone(), WebSearchKeys::resolve(store)).search(request)
}
pub struct WebSearchClient {
    config: meh_config::WebSearchConfig,
    keys: WebSearchKeys,
    endpoints: WebSearchEndpoints,
}
impl WebSearchClient {
    pub fn new(config: meh_config::WebSearchConfig, keys: WebSearchKeys) -> Self {
        Self::new_with_env(config, keys, &|k| std::env::var(k).ok())
    }
    pub fn new_with_env(
        mut config: meh_config::WebSearchConfig,
        keys: WebSearchKeys,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let get = |a, b| {
            env(a)
                .filter(|v| !v.trim().is_empty())
                .or_else(|| env(b).filter(|v| !v.trim().is_empty()))
        };
        if let Some(v) = get("MEH_RUSTXNG_URL", "RUSTXNG_URL") {
            config.rustxng_url = v;
        }
        if let Some(v) = get("MEH_SEARXNG_URL", "SEARXNG_URL") {
            config.searxng_url = Some(v);
        }
        Self {
            config,
            keys,
            endpoints: WebSearchEndpoints::default(),
        }
    }
    pub fn with_endpoints(mut self, endpoints: WebSearchEndpoints) -> Self {
        self.endpoints = endpoints;
        self
    }
    pub fn config(&self) -> &meh_config::WebSearchConfig {
        &self.config
    }
    pub fn is_configured(&self, p: WebSearchProvider) -> Result<(), String> {
        let key = match p {
            WebSearchProvider::RustXng => {
                return if self.config.rustxng_url.trim().is_empty() {
                    Err(
                        "rustxng_url is empty (configure web_search.rustxng_url or RUSTXNG_URL)"
                            .into(),
                    )
                } else {
                    Ok(())
                }
            }
            WebSearchProvider::SearXng => {
                return if self
                    .config
                    .searxng_url
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
                {
                    Err(
                        "searxng_url not set (config `web_search.searxng_url` or SEARXNG_URL)"
                            .into(),
                    )
                } else {
                    Ok(())
                }
            }
            WebSearchProvider::DuckDuckGo => return Ok(()),
            WebSearchProvider::Tavily => &self.keys.tavily,
            WebSearchProvider::Brave => &self.keys.brave,
            WebSearchProvider::Exa => &self.keys.exa,
        };
        if key.as_deref().is_none_or(|s| s.trim().is_empty()) {
            Err(format!(
                "no API key (run `meh search auth {}` or set {}_API_KEY)",
                p.id(),
                p.id().to_uppercase()
            ))
        } else {
            Ok(())
        }
    }
    pub fn search(&self, request: &WebSearchRequest) -> Result<WebSearchResponse, WebSearchError> {
        let red = |s: &str| redact_keys(s, &self.keys);
        let fail = |message: String, attempted| WebSearchError {
            message: red(&message),
            attempted,
        };
        let query = request.query.trim();
        if query.is_empty() {
            return Err(fail("query must not be empty".into(), vec![]));
        }
        let provider = request
            .provider
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.config.provider)
            .trim()
            .to_lowercase();
        let auto = provider == "auto";
        if !auto && WebSearchProvider::parse(&provider).is_none() {
            return Err(fail(format!("unknown provider {provider}; valid ids: auto, rustxng, tavily, brave, exa, searxng, duckduckgo"), vec![]));
        }
        let order = if auto {
            if self.config.fallback_order.is_empty() {
                WebSearchProvider::ALL
                    .iter()
                    .map(|p| p.id().to_string())
                    .collect()
            } else {
                self.config.fallback_order.clone()
            }
        } else {
            vec![provider]
        };
        let mut attempts = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for name in order {
            let name = name.trim().to_lowercase();
            if !seen.insert(name.clone()) {
                continue;
            }
            let Some(p) = WebSearchProvider::parse(&name) else {
                attempts.push(WebSearchAttempt {
                    provider: red(&name),
                    status: AttemptStatus::Skipped,
                    detail: Some("unknown provider".into()),
                });
                continue;
            };
            if let Err(e) = self.is_configured(p) {
                if !auto {
                    return Err(fail(format!("{name} is not configured: {e}"), attempts));
                }
                attempts.push(WebSearchAttempt {
                    provider: red(&name),
                    status: AttemptStatus::Skipped,
                    detail: Some(red(&e)),
                });
                continue;
            }
            match self.backend(p, request, query) {
                Ok(mut response) => {
                    attempts.push(WebSearchAttempt {
                        provider: red(&name),
                        status: AttemptStatus::Ok,
                        detail: Some(format!("{} results", response.results.len())),
                    });
                    response.attempted = attempts;
                    return Ok(response);
                }
                Err(e) => {
                    let e = red(&e);
                    if !auto {
                        return Err(fail(format!("{name} search failed: {e}"), attempts));
                    }
                    attempts.push(WebSearchAttempt {
                        provider: red(&name),
                        status: AttemptStatus::Failed,
                        detail: Some(e),
                    });
                }
            }
        }
        let detail = attempts
            .iter()
            .map(|a| format!("{}: {}", a.provider, a.detail.as_deref().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("; ");
        Err(fail(
            format!("all web search backends failed: {detail}"),
            attempts,
        ))
    }
    fn backend(
        &self,
        p: WebSearchProvider,
        r: &WebSearchRequest,
        query: &str,
    ) -> Result<WebSearchResponse, String> {
        use serde_json::{json, Value};
        let client = reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(self.config.timeout_secs))
            .user_agent(concat!("meh/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| e.to_string())?;
        let n = r
            .max_results
            .unwrap_or(self.config.default_max_results)
            .clamp(1, 20);
        let lang = r
            .language
            .as_ref()
            .or(self.config.default_language.as_ref());
        let raw = r
            .include_raw_content
            .unwrap_or(self.config.include_raw_content);
        let geturl = |base: &str| reqwest::Url::parse(base).map_err(|e| e.to_string());
        let send = |resp: reqwest::blocking::Response| -> Result<String, String> {
            let status = resp.status();
            let body = resp.text().map_err(|e| e.to_string())?;
            if !status.is_success() {
                Err(format!(
                    "HTTP {}: {}",
                    status.as_u16(),
                    // Redact before truncating so a key straddling the cut cannot leak.
                    redact_keys(&body, &self.keys)
                        .chars()
                        .take(200)
                        .collect::<String>()
                ))
            } else {
                Ok(body)
            }
        };
        let body = match p {
            WebSearchProvider::RustXng | WebSearchProvider::SearXng => {
                let base = if matches!(p, WebSearchProvider::RustXng) {
                    &self.config.rustxng_url
                } else {
                    self.config.searxng_url.as_ref().unwrap()
                };
                let mut u = geturl(&format!("{}/search", base.trim_end_matches('/')))?;
                {
                    let mut q = u.query_pairs_mut();
                    q.append_pair("q", query).append_pair("format", "json");
                    if matches!(p, WebSearchProvider::RustXng) {
                        q.append_pair("max_results", &n.to_string());
                        if !r.include_domains.is_empty() {
                            q.append_pair("include_domains", &r.include_domains.join(","));
                        }
                        if !r.exclude_domains.is_empty() {
                            q.append_pair("exclude_domains", &r.exclude_domains.join(","));
                        }
                        if raw {
                            q.append_pair("include_raw_content", "1");
                        }
                    }
                    if let Some(l) = lang {
                        q.append_pair("language", l);
                    }
                    if let Some(t) = &r.time_range {
                        q.append_pair("time_range", t);
                    }
                    if !r.engines.is_empty() {
                        q.append_pair("engines", &r.engines.join(","));
                    }
                }
                let mut req = client.get(u);
                if matches!(p, WebSearchProvider::RustXng) {
                    if let Some(k) = &self.keys.rustxng {
                        req = req.bearer_auth(k);
                    }
                }
                send(req.send().map_err(|e| e.to_string())?)?
            }
            WebSearchProvider::Tavily => {
                let mut v = json!({"api_key":self.keys.tavily,"query":query,"max_results":n,"search_depth":"basic","include_domains":r.include_domains,"exclude_domains":r.exclude_domains,"include_raw_content":raw,"include_answer":true,"topic":"general"});
                if let Some(t) = &r.time_range {
                    v["time_range"] = json!(t);
                }
                send(
                    client
                        .post(&self.endpoints.tavily)
                        .json(&v)
                        .send()
                        .map_err(|e| e.to_string())?,
                )?
            }
            WebSearchProvider::Brave => {
                let mut u = geturl(&self.endpoints.brave)?;
                {
                    let mut q = u.query_pairs_mut();
                    q.append_pair("q", query)
                        .append_pair("count", &n.to_string());
                    if let Some(l) = lang {
                        q.append_pair("search_lang", l);
                    }
                    if let Some(t) = r.time_range.as_deref().and_then(|t| match t {
                        "day" => Some("pd"),
                        "week" => Some("pw"),
                        "month" => Some("pm"),
                        "year" => Some("py"),
                        _ => None,
                    }) {
                        q.append_pair("freshness", t);
                    }
                }
                send(
                    client
                        .get(u)
                        .header("X-Subscription-Token", self.keys.brave.as_deref().unwrap())
                        .header("Accept", "application/json")
                        .send()
                        .map_err(|e| e.to_string())?,
                )?
            }
            WebSearchProvider::Exa => {
                let mut v = json!({"query":query,"numResults":n,"type":"auto"});
                if !r.include_domains.is_empty() {
                    v["includeDomains"] = json!(r.include_domains);
                }
                if !r.exclude_domains.is_empty() {
                    v["excludeDomains"] = json!(r.exclude_domains);
                }
                if raw {
                    v["contents"] = json!({"text":true});
                }
                send(
                    client
                        .post(&self.endpoints.exa)
                        .header("x-api-key", self.keys.exa.as_deref().unwrap())
                        .json(&v)
                        .send()
                        .map_err(|e| e.to_string())?,
                )?
            }
            WebSearchProvider::DuckDuckGo => {
                let mut form = vec![("q", query)];
                // DuckDuckGo's `kl` takes region codes (e.g. `jp-jp`), not bare languages.
                if let Some(l) = lang.filter(|l| l.contains('-')) {
                    form.push(("kl", l));
                }
                let response = client
                    .post(&self.endpoints.duckduckgo_html)
                    .form(&form)
                    .send()
                    .map_err(|e| e.to_string())?;
                let status = response.status();
                let html = response.text().map_err(|e| e.to_string())?;
                let lower = html.to_lowercase();
                let results = if [202, 403, 429].contains(&status.as_u16())
                    || ["anomaly-modal", "captcha", "challenge-form"]
                        .iter()
                        .any(|s| lower.contains(s))
                {
                    vec![]
                } else {
                    parse_ddg_html(&html)
                };
                if !results.is_empty() {
                    return Ok(self.finish(p, query, results, None, vec![], vec![], r, n));
                }
                let mut u = geturl(&self.endpoints.duckduckgo_api)?;
                u.query_pairs_mut()
                    .append_pair("q", query)
                    .append_pair("format", "json")
                    .append_pair("no_html", "1")
                    .append_pair("skip_disambig", "1");
                let data = client
                    .get(u)
                    .send()
                    .map_err(|e| e.to_string())
                    .and_then(send)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                let mut results = Vec::new();
                let mut answer = None;
                if let Some(v) = data {
                    let abstract_text = strval(&v, "AbstractText");
                    let url = strval(&v, "AbstractURL");
                    if !url.is_empty() {
                        results.push(result(strval(&v, "Heading"), url, abstract_text.clone()));
                    }
                    fn topics(v: &Value, out: &mut Vec<WebSearchResult>) {
                        if let Some(a) = v.as_array() {
                            for x in a {
                                let url = strval(x, "FirstURL");
                                if !url.is_empty() {
                                    let t = strval(x, "Text");
                                    out.push(result(t.clone(), url, t));
                                }
                                topics(&x["Topics"], out);
                            }
                        }
                    }
                    topics(&v["RelatedTopics"], &mut results);
                    answer = opt(&v, "Answer").or_else(|| opt(&v, "AbstractText"));
                }
                if results.is_empty() {
                    return Err("DuckDuckGo returned a bot challenge or no results; configure RustXNG (rustxng_url) or an API backend (`meh search auth tavily`)".into());
                }
                return Ok(self.finish(p, query, results, answer, vec![], vec![], r, n));
            }
        };
        let v: Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        let rows = if matches!(p, WebSearchProvider::Brave) {
            &v["web"]["results"]
        } else {
            &v["results"]
        };
        let mut results = Vec::new();
        if let Some(rows) = rows.as_array() {
            for x in rows {
                let snippet = match p {
                    WebSearchProvider::Brave => clean(&strval(x, "description")),
                    WebSearchProvider::Exa => opt(x, "summary")
                        .or_else(|| x["highlights"][0].as_str().map(str::to_owned))
                        .unwrap_or_else(|| strval(x, "text").chars().take(300).collect()),
                    _ => opt(x, "content").unwrap_or_else(|| strval(x, "snippet")),
                };
                let mut item = result(strval(x, "title"), strval(x, "url"), snippet);
                item.raw_content = if matches!(p, WebSearchProvider::Exa) {
                    if raw {
                        opt(x, "text")
                    } else {
                        None
                    }
                } else {
                    opt(x, "raw_content")
                };
                item.engine =
                    opt(x, "engine").or_else(|| x["engines"][0].as_str().map(str::to_owned));
                item.published_date = opt(x, "publishedDate")
                    .or_else(|| opt(x, "published_date"))
                    .or_else(|| opt(x, "age"))
                    .or_else(|| opt(x, "page_age"));
                item.score = x["score"].as_f64();
                results.push(item);
            }
        }
        let answer = opt(&v, "answer")
            .or_else(|| v["answers"][0].as_str().map(str::to_owned))
            .or_else(|| opt(&v["answers"][0], "answer"));
        let diag = |key| {
            v[key]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            if let Some(s) = x.as_str() {
                                Some(s.to_owned())
                            } else {
                                x.as_array().map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str())
                                        .collect::<Vec<_>>()
                                        .join(": ")
                                })
                            }
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(self.finish(
            p,
            query,
            results,
            answer,
            diag("unresponsive_engines"),
            diag("suspended_engines"),
            r,
            n,
        ))
    }
    #[allow(clippy::too_many_arguments)]
    fn finish(
        &self,
        p: WebSearchProvider,
        query: &str,
        mut results: Vec<WebSearchResult>,
        answer: Option<String>,
        unresponsive: Vec<String>,
        suspended: Vec<String>,
        r: &WebSearchRequest,
        n: usize,
    ) -> WebSearchResponse {
        results.retain(|x| {
            let host = reqwest::Url::parse(&x.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_lowercase))
                .unwrap_or_default();
            let matches = |d: &String| {
                let d = d.trim().to_lowercase();
                let d = d
                    .strip_prefix("https://")
                    .or_else(|| d.strip_prefix("http://"))
                    .unwrap_or(&d);
                let d = d.split('/').next().unwrap_or(d).trim_start_matches("www.");
                host == d || host.ends_with(&format!(".{d}"))
            };
            (r.include_domains.is_empty() || r.include_domains.iter().any(matches))
                && !r.exclude_domains.iter().any(matches)
        });
        results.truncate(n);
        let red = |s: &str| redact_keys(s, &self.keys);
        for x in &mut results {
            x.title = red(&x.title);
            x.url = red(&x.url);
            x.snippet = red(&x.snippet);
            x.raw_content = x.raw_content.take().map(|s| red(&s));
            x.engine = x.engine.take().map(|s| red(&s));
            x.published_date = x.published_date.take().map(|s| red(&s));
        }
        WebSearchResponse {
            query: red(query),
            provider_used: p.id().into(),
            results,
            answer: answer.map(|s| red(&s)),
            attempted: vec![],
            unresponsive_engines: unresponsive.into_iter().map(|s| red(&s)).collect(),
            suspended_engines: suspended.into_iter().map(|s| red(&s)).collect(),
        }
    }
}
fn strval(v: &serde_json::Value, k: &str) -> String {
    v[k].as_str().unwrap_or("").to_owned()
}
fn opt(v: &serde_json::Value, k: &str) -> Option<String> {
    v[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}
fn result(title: String, url: String, snippet: String) -> WebSearchResult {
    WebSearchResult {
        title,
        url,
        snippet,
        raw_content: None,
        engine: None,
        published_date: None,
        score: None,
    }
}
fn clean(s: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '<' {
            tag = true;
        } else if c == '>' {
            tag = false;
        } else if !tag && c == '&' {
            let mut entity = String::new();
            while it.peek().is_some_and(|c| *c != ';' && entity.len() < 12) {
                entity.push(it.next().unwrap());
            }
            if it.peek() == Some(&';') {
                it.next();
                let ch = match entity.as_str() {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "nbsp" => Some(' '),
                    "#39" | "#x27" => Some('\''),
                    _ => entity
                        .strip_prefix("#x")
                        .and_then(|n| u32::from_str_radix(n, 16).ok())
                        .or_else(|| entity.strip_prefix('#').and_then(|n| n.parse().ok()))
                        .and_then(char::from_u32),
                };
                if let Some(ch) = ch {
                    out.push(ch);
                } else {
                    out.push_str(&format!("&{entity};"));
                }
            } else {
                out.push('&');
                out.push_str(&entity);
            }
        } else if !tag {
            out.push(c);
        }
    }
    out.trim().to_owned()
}
fn parse_ddg_html(html: &str) -> Vec<WebSearchResult> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("class=\"result__a\"") {
        let anchor = rest[..pos].rfind("<a").unwrap_or(pos);
        rest = &rest[anchor..];
        let Some(end) = rest.find('>') else { break };
        let attrs = &rest[..end];
        let Some(start) = attrs.find("href=\"") else {
            rest = &rest[end + 1..];
            continue;
        };
        let href = &attrs[start + 6..];
        let Some(hend) = href.find('"') else { break };
        let mut url = clean(&href[..hend]);
        rest = &rest[end + 1..];
        let Some(close) = rest.find("</a>") else {
            break;
        };
        let title = clean(&rest[..close]);
        rest = &rest[close + 4..];
        if url.starts_with("//") {
            url = format!("https:{url}");
        }
        if let Ok(u) = reqwest::Url::parse(&url) {
            if u.host_str()
                .is_some_and(|h| h == "duckduckgo.com" || h.ends_with(".duckduckgo.com"))
                && u.path() == "/l/"
            {
                if let Some((_, v)) = u.query_pairs().find(|(k, _)| k == "uddg") {
                    url = v.into_owned();
                }
            }
        }
        let snippet = rest
            .find("class=\"result__snippet\"")
            .and_then(|i| {
                let s = &rest[i..];
                let start = s.find('>')?;
                let s = &s[start + 1..];
                let end = s
                    .find("</div>")
                    .or_else(|| s.find("</a>"))
                    .or_else(|| s.find("</span>"))?;
                Some(clean(&s[..end]))
            })
            .unwrap_or_default();
        out.push(result(title, url, snippet));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
        thread::JoinHandle,
    };

    fn mock(
        responses: Vec<(u16, &'static str, String)>,
    ) -> (String, mpsc::Receiver<String>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        let join = std::thread::spawn(move || {
            for (code, content_type, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = Vec::new();
                let mut chunk = [0; 1024];
                loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..end]);
                        let len = headers
                            .lines()
                            .find_map(|l| {
                                l.split_once(':')
                                    .filter(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if buf.len() >= end + 4 + len {
                            break;
                        }
                    }
                }
                let raw = String::from_utf8_lossy(&buf).into_owned();
                let _ = tx.send(raw);
                let _ = write!(stream, "HTTP/1.1 {code} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        (format!("http://{addr}"), rx, join)
    }
    fn closed_port_url() -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    }
    fn client(config: meh_config::WebSearchConfig, keys: WebSearchKeys) -> WebSearchClient {
        WebSearchClient::new_with_env(config, keys, &|_| None)
    }
    fn req(provider: &str) -> WebSearchRequest {
        WebSearchRequest {
            query: "hello world".into(),
            provider: Some(provider.into()),
            ..Default::default()
        }
    }

    #[test]
    fn rustxng_http_matrix_and_mapping() {
        let body = r#"{"results":[{"title":"A","url":"https://example.com/a","content":"snippet","raw_content":"raw","engine":"google","publishedDate":"today","score":0.8},{"title":"B","url":"https://sub.example.com/b","content":"two","score":0.5},{"title":"C","url":"https://elsewhere.test/"}],"answers":["42"],"unresponsive_engines":[["google","timeout"],"bing"],"suspended_engines":["ddg"]}"#;
        let (url, rx, j) = mock(vec![(200, "application/json", body.into())]);
        let c = meh_config::WebSearchConfig {
            rustxng_url: format!("{url}/"),
            ..Default::default()
        };
        let client = client(
            c,
            WebSearchKeys {
                rustxng: Some("tok".into()),
                ..Default::default()
            },
        );
        let r = WebSearchRequest {
            max_results: Some(2),
            language: Some("ja".into()),
            time_range: Some("week".into()),
            engines: vec!["google".into(), "bing".into()],
            include_domains: vec!["example.com".into()],
            include_raw_content: Some(true),
            ..req("rustxng")
        };
        let out = client.search(&r).unwrap();
        let raw = rx.recv().unwrap().to_lowercase();
        j.join().unwrap();
        for s in [
            "get /search?",
            "q=hello+world",
            "format=json",
            "max_results=2",
            "language=ja",
            "time_range=week",
            "engines=google%2cbing",
            "include_domains=example.com",
            "include_raw_content=1",
            "authorization: bearer tok",
        ] {
            assert!(raw.contains(s), "{s}: {raw}");
        }
        assert_eq!(out.provider_used, "rustxng");
        assert_eq!(out.results.len(), 2);
        assert_eq!(out.results[0].snippet, "snippet");
        assert_eq!(out.results[0].raw_content.as_deref(), Some("raw"));
        assert_eq!(out.results[0].engine.as_deref(), Some("google"));
        assert_eq!(out.results[0].published_date.as_deref(), Some("today"));
        assert_eq!(out.results[0].score, Some(0.8));
        assert_eq!(out.answer.as_deref(), Some("42"));
        assert_eq!(out.unresponsive_engines, vec!["google: timeout", "bing"]);
        assert_eq!(out.suspended_engines, vec!["ddg"]);
    }
    #[test]
    fn tavily_brave_exa_searxng_request_matrices() {
        let (u, rx, j) = mock(vec![(
            200,
            "application/json",
            r#"{"results":[{"title":"T","url":"https://example.com","content":"S"}],"answer":"A"}"#
                .into(),
        )]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                tavily: Some("key".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily: u,
            ..Default::default()
        });
        let mut r = req("tavily");
        r.include_raw_content = Some(true);
        let o = c.search(&r).unwrap();
        let raw = rx.recv().unwrap();
        j.join().unwrap();
        assert!(raw.starts_with("POST "));
        assert!(!raw.lines().next().unwrap().contains("key"));
        assert!(raw.contains("\"api_key\":\"key\""));
        assert!(raw.contains("\"include_answer\":true"));
        assert!(raw.contains("\"include_raw_content\":true"));
        assert_eq!(o.answer.as_deref(), Some("A"));
        assert_eq!(o.results[0].snippet, "S");
        let (u,rx,j)=mock(vec![(200,"application/json",r#"{"web":{"results":[{"title":"B","url":"https://example.com","description":"<strong>Hi</strong> &amp; bye","age":"today"},{"title":"X","url":"https://blocked.com"}]}}"#.into())]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                brave: Some("br".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            brave: u,
            ..Default::default()
        });
        let mut r = req("brave");
        r.max_results = Some(10);
        r.time_range = Some("week".into());
        r.language = Some("en".into());
        r.exclude_domains = vec!["blocked.com".into()];
        let o = c.search(&r).unwrap();
        let raw = rx.recv().unwrap().to_lowercase();
        j.join().unwrap();
        assert!(raw.contains("x-subscription-token: br"));
        assert!(raw.contains("count=10"));
        assert!(raw.contains("freshness=pw"));
        assert!(raw.contains("search_lang=en"));
        assert_eq!(o.results.len(), 1);
        assert_eq!(o.results[0].snippet, "Hi & bye");
        assert_eq!(o.results[0].published_date.as_deref(), Some("today"));
        let (u,rx,j)=mock(vec![(200,"application/json",r#"{"results":[{"title":"E","url":"https://example.com","summary":"sum","text":"long"}]}"#.into())]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                exa: Some("ex".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            exa: u,
            ..Default::default()
        });
        let mut er = req("exa");
        er.max_results = Some(10);
        let o = c.search(&er).unwrap();
        let raw = rx.recv().unwrap().to_lowercase();
        j.join().unwrap();
        assert!(raw.contains("x-api-key: ex"));
        assert!(raw.contains("\"numresults\":10"));
        assert!(!raw.contains("\"contents\""));
        assert_eq!(o.results[0].snippet, "sum");
        let cfg = meh_config::WebSearchConfig {
            searxng_url: Some("http://127.0.0.1:1".into()),
            ..Default::default()
        };
        let e = client(cfg, Default::default())
            .search(&req("searxng"))
            .unwrap_err();
        assert!(e.message.contains("search failed"));
    }
    #[test]
    fn exa_raw_content_and_snippet_fallbacks() {
        let (u,rx,j)=mock(vec![(200,"application/json",r#"{"results":[{"title":"H","url":"https://example.com","highlights":["highlight"],"text":"text"},{"title":"P","url":"https://example.com/2","text":"prefix"}]}"#.into())]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                exa: Some("k".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            exa: u,
            ..Default::default()
        });
        let mut r = req("exa");
        r.include_raw_content = Some(true);
        let o = c.search(&r).unwrap();
        let raw = rx.recv().unwrap().to_lowercase();
        j.join().unwrap();
        assert!(raw.contains("\"contents\":{\"text\":true}"));
        assert_eq!(o.results[0].snippet, "highlight");
        assert_eq!(o.results[0].raw_content.as_deref(), Some("text"));
        assert_eq!(o.results[1].snippet, "prefix");
    }
    #[test]
    fn duckduckgo_html_fallback_and_bot_challenge() {
        let html = r#"<a href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa" class="result__a">A &amp; B</a><div class="result__snippet">one &amp; two</div><a href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fother.com" class="result__a">Second</a><div class="result__snippet">two</div>"#;
        let (u, rx, j) = mock(vec![(200, "text/html", html.into())]);
        let c = client(Default::default(), Default::default()).with_endpoints(WebSearchEndpoints {
            duckduckgo_html: u,
            ..Default::default()
        });
        let o = c.search(&req("duckduckgo")).unwrap();
        let raw = rx.recv().unwrap();
        j.join().unwrap();
        assert!(raw.starts_with("POST "));
        assert!(raw.contains("q=hello+world"));
        assert_eq!(o.results.len(), 2);
        assert_eq!(o.results[0].url, "https://example.com/a");
        assert_eq!(o.results[0].title, "A & B");
        let (h, _, jh) = mock(vec![(429, "text/html", "anomaly-modal".into())]);
        let (a,ra,ja)=mock(vec![(200,"application/json",r#"{"AbstractURL":"https://example.org","Heading":"Answer","AbstractText":"summary","RelatedTopics":[{"Topics":[{"FirstURL":"https://nested.org","Text":"Nested"}]}]}"#.into())]);
        let c = client(Default::default(), Default::default()).with_endpoints(WebSearchEndpoints {
            duckduckgo_html: h,
            duckduckgo_api: a,
            ..Default::default()
        });
        let o = c.search(&req("duckduckgo")).unwrap();
        let _ = ra.recv().unwrap();
        ja.join().unwrap();
        jh.join().unwrap();
        assert!(o.results.iter().any(|x| x.url == "https://nested.org"));
        assert_eq!(o.answer.as_deref(), Some("summary"));
        let (h, _, jh) = mock(vec![(200, "text/html", "anomaly-modal".into())]);
        let (a, _, ja) = mock(vec![(200, "application/json", "{}".into())]);
        let c = client(Default::default(), Default::default()).with_endpoints(WebSearchEndpoints {
            duckduckgo_html: h,
            duckduckgo_api: a,
            ..Default::default()
        });
        assert!(c
            .search(&req("duckduckgo"))
            .unwrap_err()
            .message
            .contains("bot challenge"));
        jh.join().unwrap();
        ja.join().unwrap();
    }
    #[test]
    fn auto_fallback_duplicates_unknowns_and_request_override() {
        let (u, rx, j) = mock(vec![(
            200,
            "application/json",
            r#"{"results":[{"title":"ok","url":"https://example.com"}]}"#.into(),
        )]);
        let cfg = meh_config::WebSearchConfig {
            provider: "auto".into(),
            rustxng_url: closed_port_url(),
            fallback_order: vec![
                "rustxng".into(),
                "brave".into(),
                "tavily".into(),
                "duckduckgo".into(),
            ],
            ..Default::default()
        };
        let c = client(
            cfg,
            WebSearchKeys {
                tavily: Some("k".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily: u,
            ..Default::default()
        });
        let o = c
            .search(&WebSearchRequest {
                query: "hi".into(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(o.provider_used, "tavily");
        assert!(matches!(o.attempted[0].status, AttemptStatus::Failed));
        assert!(matches!(o.attempted[1].status, AttemptStatus::Skipped));
        assert!(matches!(o.attempted[2].status, AttemptStatus::Ok));
        assert_eq!(o.attempted.len(), 3);
        let _ = rx.recv().unwrap();
        j.join().unwrap();
        let cfg = meh_config::WebSearchConfig {
            provider: "tavily".into(),
            rustxng_url: closed_port_url(),
            ..Default::default()
        };
        let c = client(cfg, Default::default());
        let e = c
            .search(&WebSearchRequest {
                query: "hi".into(),
                provider: Some("rustxng".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(e.message.contains("rustxng search failed"));
    }
    #[test]
    fn defaults_and_text_footer() {
        let (u, rx, j) = mock(vec![(
            200,
            "application/json",
            r#"{"results":[{"title":"T","url":"https://example.com"}]}"#.into(),
        )]);
        let cfg = meh_config::WebSearchConfig {
            default_max_results: 3,
            default_language: Some("ja".into()),
            ..Default::default()
        };
        let c = client(
            cfg,
            WebSearchKeys {
                tavily: Some("testkey".into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily: u,
            ..Default::default()
        });
        let o = c.search(&req("tavily")).unwrap();
        let raw = rx.recv().unwrap();
        j.join().unwrap();
        assert!(raw.contains("\"max_results\":3"));
        assert_eq!(o.results.len(), 1);
        let t = o.to_text();
        assert!(t.contains("Search results from tavily:"));
        assert!(t.contains("1. T\nhttps://example.com"));
        let cfg = meh_config::WebSearchConfig {
            provider: "auto".into(),
            fallback_order: vec!["mystery".into(), "mystery".into()],
            ..Default::default()
        };
        let e = client(cfg, Default::default())
            .search(&WebSearchRequest {
                query: "x".into(),
                ..Default::default()
            })
            .unwrap_err();
        assert!(e.message.starts_with("all web search backends failed"));
        assert_eq!(e.attempted.len(), 1);
        assert_eq!(e.attempted[0].detail.as_deref(), Some("unknown provider"));
    }
    #[test]
    fn keys_are_not_debugged() {
        let keys = WebSearchKeys::resolve_with(None, &|name| {
            (name == "TAVILY_API_KEY").then(|| "secret-value".into())
        });
        assert!(!format!("{keys:?}").contains("secret-value"));
        assert_eq!(keys.values(), vec!["secret-value"]);
    }
    #[test]
    fn rejects_invalid_requests() {
        assert!(WebSearchRequest::from_tool_args(&serde_json::json!({"query":" "})).is_err());
        assert!(WebSearchRequest::from_tool_args(
            &serde_json::json!({"query":"hi", "time_range":"today"})
        )
        .is_err());
    }
    #[test]
    fn html_results_decode_redirects_and_entities() {
        let html = r#"<a href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fx%3D1%26y%3D2" class="result__a">Hello &amp; world</a><div class="result__snippet">A <b>test</b> &#39;ok&#39;</div>"#;
        let results = parse_ddg_html(html);
        assert_eq!(results[0].url, "https://example.com/a?x=1&y=2");
        assert_eq!(results[0].title, "Hello & world");
        assert_eq!(results[0].snippet, "A test 'ok'");
    }
    #[test]
    fn explicit_missing_key_is_actionable_and_override_applies() {
        let client = WebSearchClient::new_with_env(
            meh_config::WebSearchConfig::default(),
            WebSearchKeys::default(),
            &|k| (k == "MEH_RUSTXNG_URL").then(|| "http://localhost:1234".into()),
        );
        assert_eq!(client.config().rustxng_url, "http://localhost:1234");
        let err = client
            .search(&WebSearchRequest {
                query: "test".into(),
                provider: Some("tavily".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.message.contains("TAVILY_API_KEY"));
    }
    #[test]
    fn http_error_redacts_key() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0; 8192];
            let _ = stream.read(&mut buf);
            let body = "secret-token";
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        let endpoints = WebSearchEndpoints {
            tavily: format!("http://{addr}/"),
            ..Default::default()
        };
        let client = WebSearchClient::new_with_env(
            meh_config::WebSearchConfig::default(),
            WebSearchKeys {
                tavily: Some("secret-token".into()),
                ..Default::default()
            },
            &|_| None,
        )
        .with_endpoints(endpoints);
        let error = client
            .search(&WebSearchRequest {
                query: "test".into(),
                provider: Some("tavily".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(error.message.contains("[REDACTED]"));
        assert!(!error.message.contains("secret-token"));
        thread.join().unwrap();
    }

    const SECRET: &str = "sk-SECRET-0123456789";

    /// Endpoints pointing at closed local ports, so no test can reach the real network.
    fn offline_endpoints() -> WebSearchEndpoints {
        WebSearchEndpoints {
            tavily: closed_port_url(),
            brave: closed_port_url(),
            exa: closed_port_url(),
            duckduckgo_html: closed_port_url(),
            duckduckgo_api: closed_port_url(),
        }
    }
    fn auto_config(order: &[&str]) -> meh_config::WebSearchConfig {
        meh_config::WebSearchConfig {
            provider: "auto".into(),
            fallback_order: order.iter().map(|s| (*s).into()).collect(),
            rustxng_url: closed_port_url(),
            ..Default::default()
        }
    }
    fn plain_req() -> WebSearchRequest {
        WebSearchRequest {
            query: "hello world".into(),
            ..Default::default()
        }
    }
    fn one_result() -> (u16, &'static str, String) {
        (
            200,
            "application/json",
            r#"{"results":[{"title":"T","url":"https://example.com"}]}"#.into(),
        )
    }
    fn recv(rx: &mpsc::Receiver<String>) -> String {
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("mock received no request")
    }
    /// Decoded query parameters of a captured raw request.
    fn query_of(raw: &str) -> std::collections::HashMap<String, String> {
        let target = raw.split_whitespace().nth(1).unwrap();
        reqwest::Url::parse(&format!("http://mock{target}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[test]
    fn explicit_provider_does_not_fall_back() {
        let (tavily, rx, _detached) = mock(vec![one_result()]);
        let cfg = auto_config(&["rustxng", "tavily"]);
        let c = client(
            cfg,
            WebSearchKeys {
                tavily: Some(SECRET.into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily,
            ..offline_endpoints()
        });
        let e = c.search(&req("rustxng")).unwrap_err();
        assert!(e.message.contains("rustxng search failed"), "{e}");
        assert!(e.attempted.is_empty());
        assert!(matches!(
            rx.recv_timeout(std::time::Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }

    #[test]
    fn slow_backend_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        // Detached on purpose: holds the connection open without ever replying.
        std::thread::spawn(move || {
            if let Ok((_stream, _)) = listener.accept() {
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        });
        let mut cfg = auto_config(&["rustxng"]);
        cfg.rustxng_url = url;
        cfg.timeout_secs = 1;
        let c = client(cfg, Default::default()).with_endpoints(offline_endpoints());
        let started = std::time::Instant::now();
        let e = c.search(&plain_req()).unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= std::time::Duration::from_millis(900),
            "failed before the timeout: {elapsed:?} {e}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(2500),
            "timeout not applied: {elapsed:?}"
        );
        assert_eq!(e.attempted.len(), 1);
        assert!(matches!(e.attempted[0].status, AttemptStatus::Failed));
    }

    #[test]
    fn result_fields_never_contain_api_key() {
        let body = serde_json::json!({
            "results": [{
                "title": format!("title {SECRET}"),
                "url": format!("https://example.com/p?token={SECRET}"),
                "content": format!("content {SECRET}"),
                "raw_content": format!("raw {SECRET}"),
                "engine": format!("engine {SECRET}"),
                "published_date": format!("date {SECRET}"),
            }],
            "answer": format!("answer {SECRET}"),
            "unresponsive_engines": [[SECRET, "timeout"]],
            "suspended_engines": [SECRET],
        })
        .to_string();
        let (tavily, rx, j) = mock(vec![(200, "application/json", body)]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                tavily: Some(SECRET.into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily,
            ..offline_endpoints()
        });
        let mut r = req("tavily");
        r.query = format!("find {SECRET}");
        let o = c.search(&r).unwrap();
        recv(&rx);
        j.join().unwrap();
        let hit = &o.results[0];
        for field in [
            &o.query,
            &hit.title,
            &hit.url,
            &hit.snippet,
            hit.raw_content.as_ref().unwrap(),
            hit.engine.as_ref().unwrap(),
            hit.published_date.as_ref().unwrap(),
            o.answer.as_ref().unwrap(),
            &o.unresponsive_engines[0],
            &o.suspended_engines[0],
        ] {
            assert!(field.contains("[REDACTED]"), "{field}");
            assert!(!field.contains(SECRET), "{field}");
        }
        let json = serde_json::to_string(&o).unwrap();
        assert!(!json.contains(SECRET), "{json}");
        let text = o.to_text();
        assert!(text.contains("[REDACTED]"));
        assert!(!text.contains(SECRET), "{text}");
    }

    #[test]
    fn brave_error_redacts_key_in_message_and_attempts() {
        let failure = || {
            (
                500,
                "text/plain",
                format!("upstream rejected token {SECRET}"),
            )
        };
        let keys = || WebSearchKeys {
            brave: Some(SECRET.into()),
            ..Default::default()
        };
        for auto in [false, true] {
            let (brave, rx, j) = mock(vec![failure()]);
            let c = client(auto_config(&["brave"]), keys()).with_endpoints(WebSearchEndpoints {
                brave,
                ..offline_endpoints()
            });
            let r = if auto { plain_req() } else { req("brave") };
            let e = c.search(&r).unwrap_err();
            recv(&rx);
            j.join().unwrap();
            assert!(e.message.contains("HTTP 500"), "{e}");
            assert!(e.message.contains("[REDACTED]"), "{e}");
            assert!(!e.message.contains(SECRET), "{e}");
            assert_eq!(e.attempted.len(), usize::from(auto));
            for attempt in &e.attempted {
                let detail = attempt.detail.as_deref().unwrap();
                assert!(detail.contains("[REDACTED]"), "{detail}");
                assert!(!detail.contains(SECRET), "{detail}");
            }
            assert!(!serde_json::to_string(&e).unwrap().contains(SECRET));
        }
    }

    #[test]
    fn http_error_redacts_key_straddling_truncation_boundary() {
        let body = format!("{}{SECRET}", "x".repeat(190));
        let (tavily, rx, j) = mock(vec![(500, "text/plain", body)]);
        let c = client(
            Default::default(),
            WebSearchKeys {
                tavily: Some(SECRET.into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            tavily,
            ..offline_endpoints()
        });
        let e = c.search(&req("tavily")).unwrap_err();
        recv(&rx);
        j.join().unwrap();
        assert!(!e.message.contains(&SECRET[..10]), "{e}");
    }

    #[test]
    fn max_results_is_clamped_for_rustxng_and_brave() {
        let rows = r#"[{"title":"a","url":"https://a.test"},{"title":"b","url":"https://b.test"}]"#;
        for (requested, sent, returned) in [(50, "20", 2), (0, "1", 1)] {
            let (rustxng, rx, j) = mock(vec![(
                200,
                "application/json",
                format!(r#"{{"results":{rows}}}"#),
            )]);
            let cfg = meh_config::WebSearchConfig {
                rustxng_url: rustxng,
                ..Default::default()
            };
            let mut r = req("rustxng");
            r.max_results = Some(requested);
            let o = client(cfg, Default::default()).search(&r).unwrap();
            assert_eq!(query_of(&recv(&rx))["max_results"], sent);
            j.join().unwrap();
            assert_eq!(o.results.len(), returned);

            let (brave, rx, j) = mock(vec![(
                200,
                "application/json",
                format!(r#"{{"web":{{"results":{rows}}}}}"#),
            )]);
            let c = client(
                Default::default(),
                WebSearchKeys {
                    brave: Some("br".into()),
                    ..Default::default()
                },
            )
            .with_endpoints(WebSearchEndpoints {
                brave,
                ..offline_endpoints()
            });
            let mut r = req("brave");
            r.max_results = Some(requested);
            let o = c.search(&r).unwrap();
            assert_eq!(query_of(&recv(&rx))["count"], sent);
            j.join().unwrap();
            assert_eq!(o.results.len(), returned);
        }
    }

    #[test]
    fn default_language_applies_unless_request_overrides() {
        for (requested, sent) in [(None, "ja"), (Some("en"), "en")] {
            let (rustxng, rx, j) = mock(vec![one_result()]);
            let cfg = meh_config::WebSearchConfig {
                rustxng_url: rustxng,
                default_language: Some("ja".into()),
                ..Default::default()
            };
            let mut r = req("rustxng");
            r.language = requested.map(str::to_owned);
            client(cfg, Default::default()).search(&r).unwrap();
            assert_eq!(query_of(&recv(&rx))["language"], sent);
            j.join().unwrap();
        }
    }

    #[test]
    fn include_raw_content_default_applies_unless_request_suppresses() {
        for (requested, sent) in [(None, Some("1")), (Some(false), None)] {
            let (rustxng, rx, j) = mock(vec![one_result()]);
            let cfg = meh_config::WebSearchConfig {
                rustxng_url: rustxng,
                include_raw_content: true,
                ..Default::default()
            };
            let mut r = req("rustxng");
            r.include_raw_content = requested;
            client(cfg, Default::default()).search(&r).unwrap();
            let query = query_of(&recv(&rx));
            j.join().unwrap();
            assert_eq!(query.get("include_raw_content").map(String::as_str), sent);
        }
    }

    #[test]
    fn unconfigured_explicit_backends_give_actionable_errors() {
        let c = client(Default::default(), Default::default()).with_endpoints(offline_endpoints());
        for (provider, hints) in [
            ("brave", ["meh search auth brave", "BRAVE_API_KEY"]),
            ("exa", ["meh search auth exa", "EXA_API_KEY"]),
            ("searxng", ["searxng_url", "SEARXNG_URL"]),
        ] {
            let e = c.search(&req(provider)).unwrap_err();
            assert!(e.message.contains("is not configured"), "{e}");
            for hint in hints {
                assert!(e.message.contains(hint), "{provider}: {e}");
            }
            assert!(e.attempted.is_empty());
        }
        let e = c.search(&req("bing")).unwrap_err();
        assert!(e.message.contains("unknown provider bing"), "{e}");
        for id in std::iter::once("auto").chain(WebSearchProvider::ALL.map(WebSearchProvider::id)) {
            assert!(e.message.contains(id), "{id}: {e}");
        }
        assert!(e.attempted.is_empty());
    }

    #[test]
    fn searxng_url_env_enables_searxng_in_auto_mode() {
        let (url, rx, j) = mock(vec![one_result()]);
        let cfg = auto_config(&["searxng"]);
        assert!(cfg.searxng_url.is_none());
        let c = WebSearchClient::new_with_env(cfg, Default::default(), &|k| {
            (k == "SEARXNG_URL").then(|| url.clone())
        })
        .with_endpoints(offline_endpoints());
        assert_eq!(c.config().searxng_url.as_deref(), Some(url.as_str()));
        let o = c.search(&plain_req()).unwrap();
        let raw = recv(&rx);
        j.join().unwrap();
        assert!(raw.starts_with("GET /search?"), "{raw}");
        assert_eq!(query_of(&raw)["q"], "hello world");
        assert_eq!(o.provider_used, "searxng");
    }

    #[test]
    fn meh_rustxng_url_env_takes_precedence() {
        let (preferred, rx, j) = mock(vec![one_result()]);
        let other = closed_port_url();
        let c =
            WebSearchClient::new_with_env(Default::default(), Default::default(), &|k| match k {
                "MEH_RUSTXNG_URL" => Some(preferred.clone()),
                "RUSTXNG_URL" => Some(other.clone()),
                _ => None,
            });
        assert_eq!(c.config().rustxng_url, preferred);
        let o = c.search(&req("rustxng")).unwrap();
        recv(&rx);
        j.join().unwrap();
        assert_eq!(o.provider_used, "rustxng");
    }

    #[test]
    fn all_backends_skipped_or_failed_is_an_error() {
        let (brave, rx, j) = mock(vec![(500, "text/plain", "boom".into())]);
        let cfg = auto_config(&[
            "rustxng",
            "tavily",
            "brave",
            "exa",
            "searxng",
            "duckduckgo",
            "mystery",
            "rustxng",
            " Brave ",
            "mystery",
        ]);
        let c = client(
            cfg,
            WebSearchKeys {
                brave: Some(SECRET.into()),
                ..Default::default()
            },
        )
        .with_endpoints(WebSearchEndpoints {
            brave,
            ..offline_endpoints()
        });
        let e = c.search(&plain_req()).unwrap_err();
        recv(&rx);
        j.join().unwrap();
        assert!(
            e.message.starts_with("all web search backends failed"),
            "{e}"
        );
        let attempted: Vec<_> = e
            .attempted
            .iter()
            .map(|a| {
                let status = serde_json::to_value(&a.status).unwrap();
                (a.provider.clone(), status.as_str().unwrap().to_owned())
            })
            .collect();
        let expected = [
            ("rustxng", "failed"),
            ("tavily", "skipped"),
            ("brave", "failed"),
            ("exa", "skipped"),
            ("searxng", "skipped"),
            ("duckduckgo", "failed"),
            ("mystery", "skipped"),
        ]
        .map(|(p, s)| (p.to_owned(), s.to_owned()));
        assert_eq!(attempted, expected);
    }

    #[test]
    fn blank_query_is_rejected_by_search() {
        let c = client(auto_config(&["rustxng"]), Default::default())
            .with_endpoints(offline_endpoints());
        let e = c
            .search(&WebSearchRequest {
                query: "   ".into(),
                ..Default::default()
            })
            .unwrap_err();
        assert!(e.message.contains("query must not be empty"), "{e}");
        assert!(e.attempted.is_empty());
    }

    #[test]
    fn response_serializes_with_lowercase_statuses() {
        for (status, expected) in [
            (AttemptStatus::Ok, "ok"),
            (AttemptStatus::Skipped, "skipped"),
            (AttemptStatus::Failed, "failed"),
        ] {
            let response = WebSearchResponse {
                query: "q".into(),
                provider_used: "rustxng".into(),
                results: vec![result("T".into(), "https://example.com".into(), "S".into())],
                answer: None,
                attempted: vec![WebSearchAttempt {
                    provider: "rustxng".into(),
                    status,
                    detail: None,
                }],
                unresponsive_engines: vec![],
                suspended_engines: vec![],
            };
            let json = serde_json::to_value(&response).unwrap();
            assert_eq!(json["provider_used"], "rustxng");
            assert_eq!(json["results"][0]["url"], "https://example.com");
            assert_eq!(json["attempted"][0]["status"], expected);
            let back: WebSearchResponse = serde_json::from_value(json.clone()).unwrap();
            assert_eq!(serde_json::to_value(&back).unwrap(), json);
        }
    }

    #[test]
    fn debug_output_hides_every_key() {
        let keys = WebSearchKeys {
            rustxng: Some("secret-rustxng".into()),
            tavily: Some("secret-tavily".into()),
            brave: Some("secret-brave".into()),
            exa: Some("secret-exa".into()),
        };
        for shown in [format!("{keys:?}"), format!("{keys:#?}")] {
            assert!(!shown.contains("secret-"), "{shown}");
            assert_eq!(shown.matches("<set>").count(), 4, "{shown}");
        }
    }
}
