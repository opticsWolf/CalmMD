//! Gossamer tools exposed only for Research runs with web access enabled.

use super::{encode, object_schema, take_chars, tool_error, Tool, ToolContext, ToolError};
use gossamer::providers::search::{SearchEngine, SearchProvider};
use rig_reqwest::reqwest::{self, StatusCode, Url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

const WEB_CALL_LIMIT: usize = 8;
const SEARCH_RESULTS: usize = 5;
const PAGE_BYTES: usize = 2 * 1024 * 1024;
const PAGE_CHARS: usize = 8_000;
const WEB_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Clone, Default)]
pub(super) struct WebBudget(Arc<AtomicUsize>);

impl WebBudget {
    fn admit(&self) -> Result<(), ToolError> {
        self.0
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |calls| {
                (calls < WEB_CALL_LIMIT).then_some(calls + 1)
            })
            .map(|_| ())
            .map_err(|_| tool_error("This Research run has reached its web request limit."))
    }
}

#[derive(Deserialize)]
pub(super) struct WebQuery {
    query: String,
}

pub(super) struct WebSearch(pub(super) WebBudget);

impl Tool for WebSearch {
    const NAME: &'static str = "calmmd_web_search";
    type Args = WebQuery;
    type Output = String;
    type Error = ToolError;

    fn description(&self) -> String {
        "Search the public web with DuckDuckGo via Gossamer. Send concise public keywords only. Returns titles, URLs, and snippets for citing sources.".into()
    }

    fn parameters(&self) -> Value {
        object_schema(
            json!({"query":{"type":"string","maxLength":256}}),
            &["query"],
        )
    }

    async fn call(&self, _: &mut ToolContext, args: WebQuery) -> Result<String, ToolError> {
        let query = args.query.trim();
        if query.is_empty() || query.chars().count() > 256 {
            return Err(tool_error(
                "Enter a web search query of 1 to 256 characters.",
            ));
        }
        self.0.admit()?;
        let query = query.to_owned();
        let work = tokio::task::spawn_blocking(move || {
            static SEARCH: OnceLock<Mutex<SearchEngine>> = OnceLock::new();
            let mut search = SEARCH
                .get_or_init(|| {
                    Mutex::new(SearchEngine::with_providers(
                        vec![SearchProvider::DuckDuckGo(Default::default())],
                        false,
                    ))
                })
                .try_lock()
                .map_err(|_| tool_error("Web search is busy. Try again shortly."))?;
            let result = search
                .search(&query, SEARCH_RESULTS, Some("duckduckgo"))
                .map_err(|_| tool_error("DuckDuckGo could not complete the web search."))?;
            encode(&json!({"provider":"duckduckgo", "results": search_hits(result.results)}))
        });
        tokio::time::timeout(WEB_TIMEOUT, work)
            .await
            .map_err(|_| tool_error("Web search timed out."))?
            .map_err(tool_error)?
    }
}

fn search_hits(results: Vec<Value>) -> Vec<Value> {
    results
        .into_iter()
        .filter_map(|hit| {
            let url = hit.get("url")?.as_str()?;
            let url = public_web_url(url).ok()?;
            Some(json!({
                "url": url.as_str(),
                "title": take_chars(hit["title"].as_str().unwrap_or_default(), 240),
                "snippet": take_chars(hit["snippet"].as_str().unwrap_or_default(), 600),
            }))
        })
        .take(SEARCH_RESULTS)
        .collect()
}

#[derive(Deserialize)]
pub(super) struct WebUrl {
    url: String,
}

pub(super) struct ReadWebPage(pub(super) WebBudget);

impl Tool for ReadWebPage {
    const NAME: &'static str = "calmmd_read_web_page";
    type Args = WebUrl;
    type Output = String;
    type Error = ToolError;

    fn description(&self) -> String {
        "Read a public HTML page with Gossamer and return a bounded Markdown excerpt and its final URL. Use the final URL when citing the page.".into()
    }

    fn parameters(&self) -> Value {
        object_schema(
            json!({"url":{"type":"string","format":"uri","maxLength":2048}}),
            &["url"],
        )
    }

    async fn call(&self, _: &mut ToolContext, args: WebUrl) -> Result<String, ToolError> {
        let url = public_web_url(&args.url)?;
        self.0.admit()?;
        tokio::time::timeout(WEB_TIMEOUT, read_page(url))
            .await
            .map_err(|_| tool_error("Reading the web page timed out."))?
    }
}

fn public_web_url(raw: &str) -> Result<Url, ToolError> {
    let error =
        || tool_error("Enter a public HTTP or HTTPS URL without credentials or a custom port.");
    if raw.len() > 2_048 {
        return Err(error());
    }
    let mut url = Url::parse(raw).map_err(|_| error())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(error());
    }
    url.set_fragment(None);
    Ok(url)
}

async fn public_client(url: &Url) -> Result<reqwest::Client, ToolError> {
    let host = url
        .host_str()
        .ok_or_else(|| tool_error("The web URL has no host."))?;
    let hostname = host.trim_start_matches('[').trim_end_matches(']');
    let port = url
        .port_or_known_default()
        .ok_or_else(|| tool_error("Unsupported web URL."))?;
    let addresses: Vec<_> = if let Ok(ip) = hostname.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((hostname, port))
            .await
            .map_err(|_| tool_error("Could not resolve the website host."))?
            .collect()
    };
    let ips: Vec<_> = addresses.iter().map(SocketAddr::ip).collect();
    gossamer::ssrf::check_url_impl(url.as_str(), false, &move |_, _| Ok(ips.clone()), None)
        .map_err(tool_error)?;
    // Pin the already validated addresses, so a second DNS lookup cannot
    // change the destination. Each redirect is checked separately.
    reqwest::Client::builder()
        .user_agent(gossamer::USER_AGENT)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(hostname, &addresses)
        .build()
        .map_err(tool_error)
}

async fn fetch_body(mut response: reqwest::Response, limit: usize) -> Result<String, ToolError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(tool_error)? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(tool_error("The website response exceeded the size limit."));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn check_robots(client: &reqwest::Client, url: &Url) -> Result<(), ToolError> {
    let robots = url.join("/robots.txt").map_err(tool_error)?;
    let response = client.get(robots).send().await.map_err(tool_error)?;
    if response.status() == StatusCode::NOT_FOUND || response.status() == StatusCode::GONE {
        return Ok(());
    }
    if !response.status().is_success() {
        return Err(tool_error(
            "The website's robots.txt rules could not be verified.",
        ));
    }
    let text = fetch_body(response, 512 * 1024).await?;
    let (rules, delay) = gossamer::robots::parse_robots(&text, "gossamer");
    let target = url.query().map_or_else(
        || url.path().to_owned(),
        |query| format!("{}?{query}", url.path()),
    );
    if !gossamer::robots::match_rules(&rules, &target) {
        return Err(tool_error("The website's robots.txt disallows this page."));
    }
    if let Some(delay) = delay.filter(|delay| delay.is_finite() && *delay > 0.0) {
        if delay >= WEB_TIMEOUT.as_secs_f64() {
            return Err(tool_error(
                "The website's crawl delay exceeds the web request timeout.",
            ));
        }
        tokio::time::sleep(Duration::from_secs_f64(delay)).await;
    }
    Ok(())
}

async fn read_page(mut url: Url) -> Result<String, ToolError> {
    for _ in 0..=3 {
        let client = public_client(&url).await?;
        check_robots(&client, &url).await?;
        let response = client.get(url.clone()).send().await.map_err(tool_error)?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    tool_error("The website redirected without providing a destination.")
                })?;
            url = public_web_url(url.join(location).map_err(tool_error)?.as_str())?;
            continue;
        }
        let response = response.error_for_status().map_err(tool_error)?;
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !content_type.starts_with("text/html")
            && !content_type.starts_with("application/xhtml+xml")
        {
            return Err(tool_error("This web tool reads HTML pages."));
        }
        let html = fetch_body(response, PAGE_BYTES).await?;
        return tokio::task::spawn_blocking(move || {
            let (markdown, _, _) =
                gossamer::fetch::process_html_pairs(&html, url.as_str(), 0).map_err(tool_error)?;
            encode(&json!({
                "url": url.as_str(),
                "fetched_at": chrono::Utc::now().to_rfc3339(),
                "markdown": take_chars(&markdown, PAGE_CHARS),
                "truncated": markdown.chars().count() > PAGE_CHARS,
            }))
        })
        .await
        .map_err(tool_error)?;
    }
    Err(tool_error("The website redirected too many times."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_output_keeps_citations_and_rejects_non_web_results() {
        let hits = search_hits(vec![
            json!({"url":"file:///secret", "title":"Local"}),
            json!({"url":"https://example.com/a#fragment", "title":"Example", "snippet":"A source"}),
        ]);
        assert_eq!(
            hits,
            vec![json!({"url":"https://example.com/a","title":"Example","snippet":"A source"})]
        );
    }

    #[tokio::test]
    async fn page_transport_rejects_private_literal_before_connecting() {
        let url = public_web_url("http://127.0.0.1/").unwrap();
        assert!(public_client(&url).await.is_err());
        assert!(public_web_url("https://example.com:9443/").is_err());
    }
}
