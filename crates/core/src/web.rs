use crate::secret::Secret;
use reqwest::{Client, StatusCode, Url, header};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Mutex, PoisonError},
    time::Duration,
};
use tokio::time::Instant;

const PAGE_BYTES: usize = 1 << 20;
const REDIRECTS: usize = 3;
const SPACING: Duration = Duration::from_secs(1);
const RESULTS: usize = 5;
const LINKS: usize = 40;
const HOSTS: usize = 256;
pub(crate) const PAGE_SHOWN: usize = 8 * 1024;
const CACHED: usize = 256;
pub(crate) const EVERY: Duration = Duration::from_secs(3600);
const GONE: [&str; 2] = ["the site answered 404", "the site answered 410"];
const TAVILY: &str = "https://api.tavily.com/search";

#[derive(Clone, Debug)]
pub(crate) enum Search {
    Searx(Url),
    Tavily(Secret),
}

impl Search {
    pub(crate) fn parse(service: &str, key: Option<Secret>) -> Result<Self, &'static str> {
        if service == "tavily" {
            return key
                .map(Self::Tavily)
                .ok_or("TAVILY_API_KEY is not set where Ren was started");
        }
        let url = Url::parse(service).map_err(|_| "use `tavily` or a SearXNG address")?;
        if matches!(url.scheme(), "http" | "https") && url.host().is_some() {
            Ok(Self::Searx(url))
        } else {
            Err("use `tavily` or a SearXNG address")
        }
    }

    fn own(&self) -> Option<&Url> {
        match self {
            Self::Searx(url) => Some(url),
            Self::Tavily(_) => None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Web {
    visited: Mutex<HashMap<String, Instant>>,
    pages: Mutex<HashMap<String, Cached>>,
    every: Mutex<Option<Duration>>,
}

#[derive(Debug)]
struct Cached {
    found: Option<Found>,
    at: Instant,
    gone: Option<Instant>,
}

#[derive(Clone, Debug)]
struct Found {
    tag: Option<String>,
    modified: Option<String>,
    url: Url,
    kind: String,
    body: String,
    cut: bool,
}

impl Web {
    async fn pace(&self, host: &str) {
        let due = {
            let mut visited = self.visited.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            if visited.len() >= HOSTS {
                visited.retain(|_, due| *due > now);
            }
            let due = visited
                .get(host)
                .map_or(now, |last| (*last + SPACING).max(now));
            visited.insert(host.to_owned(), due);
            due
        };
        tokio::time::sleep_until(due).await;
    }

    pub(crate) async fn search(&self, search: &Search, query: &str) -> Result<String, String> {
        let answer = match search {
            Search::Searx(base) => {
                let mut url = base.clone();
                url.path_segments_mut()
                    .map_err(|()| "the search address cannot be used".to_owned())?
                    .pop_if_empty()
                    .push("search");
                url.query_pairs_mut()
                    .append_pair("q", query)
                    .append_pair("format", "json");
                self.get(url, search.own(), None).await?.body
            }
            Search::Tavily(key) => {
                self.pace("api.tavily.com").await;
                let body = serde_json::json!({ "query": query, "max_results": RESULTS });
                let client = builder().build().map_err(|e| e.to_string())?;
                let response = client
                    .post(TAVILY)
                    .bearer_auth(key.expose())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body.to_string())
                    .send()
                    .await
                    .map_err(|_| "the search service could not be reached".to_owned())?;
                accepted(&response)?;
                read(response).await?.0
            }
        };
        results(&answer)
    }

    pub(crate) async fn page(
        &self,
        address: &str,
        search: Option<&Search>,
        from: usize,
    ) -> Result<String, String> {
        let url = Url::parse(address).map_err(|_| "that is not a web address".to_owned())?;
        let found = self.get(url, search.and_then(Search::own), None).await?;
        self.remember(address, Some(found.clone()), None);
        Ok(shown(found, from))
    }

    pub(crate) fn every(&self) -> Duration {
        let every = self.every.lock().unwrap_or_else(PoisonError::into_inner);
        every.unwrap_or(EVERY)
    }

    pub(crate) fn check_every(&self, every: Duration) {
        *self.every.lock().unwrap_or_else(PoisonError::into_inner) = Some(every);
    }

    fn remember(&self, address: &str, found: Option<Found>, gone: Option<Instant>) {
        let mut pages = self.pages.lock().unwrap_or_else(PoisonError::into_inner);
        if pages.len() >= CACHED
            && !pages.contains_key(address)
            && let Some(oldest) = pages
                .iter()
                .min_by_key(|(_, page)| page.at)
                .map(|(address, _)| address.clone())
        {
            pages.remove(&oldest);
        }
        pages.insert(
            address.to_owned(),
            Cached {
                found,
                at: Instant::now(),
                gone,
            },
        );
    }

    pub(crate) async fn again(
        &self,
        address: &str,
        search: Option<&Search>,
        from: usize,
        max_age: Duration,
    ) -> Option<String> {
        let (previous, gone) = {
            let pages = self.pages.lock().unwrap_or_else(PoisonError::into_inner);
            match pages.get(address) {
                Some(page) if page.gone.is_none() && page.at.elapsed() < max_age => {
                    return page.found.clone().map(|found| shown(found, from));
                }
                Some(page) => (page.found.clone(), page.gone),
                None => (None, None),
            }
        };
        let url = Url::parse(address).ok()?;
        let own = search.and_then(Search::own);
        match self.get(url, own, previous.as_ref()).await {
            Ok(found) => {
                self.remember(address, Some(found.clone()), None);
                Some(shown(found, from))
            }
            Err(error) if GONE.contains(&error.as_str()) => match gone {
                Some(first) if first.elapsed() >= self.every() / 12 => {
                    Some("error: the page is gone".to_owned())
                }
                _ => {
                    self.remember(address, previous, gone.or_else(|| Some(Instant::now())));
                    None
                }
            },
            Err(_) => None,
        }
    }

    async fn get(
        &self,
        mut url: Url,
        own: Option<&Url>,
        previous: Option<&Found>,
    ) -> Result<Found, String> {
        for _ in 0..=REDIRECTS {
            let (host, pinned) = pin(&url, own).await?;
            self.pace(&host).await;
            let client = builder()
                .resolve(&host, pinned)
                .build()
                .map_err(|e| e.to_string())?;
            let mut request = client
                .get(url.clone())
                .header(header::ACCEPT, "text/html, text/plain, application/json")
                .header(header::ACCEPT_ENCODING, "identity");
            if let Some(previous) = previous.filter(|previous| previous.url == url) {
                if let Some(tag) = &previous.tag {
                    request = request.header(header::IF_NONE_MATCH, tag);
                }
                if let Some(modified) = &previous.modified {
                    request = request.header(header::IF_MODIFIED_SINCE, modified);
                }
            }
            let response = request
                .send()
                .await
                .map_err(|_| "the page could not be reached".to_owned())?;
            if response.status() == StatusCode::NOT_MODIFIED
                && let Some(previous) = previous
            {
                return Ok(previous.clone());
            }
            if response.status().is_redirection() {
                let next = response
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|to| to.to_str().ok())
                    .and_then(|to| url.join(to).ok());
                url = next.ok_or("the page moved without saying where")?;
                continue;
            }
            accepted(&response)?;
            let kind = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|kind| kind.to_str().ok())
                .unwrap_or("text/plain")
                .to_ascii_lowercase();
            if !["text/", "json", "xml"].iter().any(|ok| kind.contains(ok)) {
                return Err("only text pages can be read".to_owned());
            }
            let kept = |name| {
                let value = response.headers().get(name)?.to_str().ok()?;
                Some(value.to_owned())
            };
            let (tag, modified) = (kept(header::ETAG), kept(header::LAST_MODIFIED));
            let (body, cut) = read(response).await?;
            return Ok(Found {
                tag,
                modified,
                url,
                kind,
                body,
                cut,
            });
        }
        Err("the page moved too many times".to_owned())
    }
}

fn shown(found: Found, from: usize) -> String {
    let (text, links) = if found.kind.contains("html") {
        readable(&found.body, &found.url)
    } else {
        (found.body, Vec::new())
    };
    let mut shown = format!("address: {}\n", found.url);
    if !links.is_empty() {
        shown.push_str("links on this site:\n");
        for link in links {
            shown.push_str(&format!("url: {link}\n"));
        }
    }
    shown.push('\n');
    shown.extend(text.chars().skip(from));
    if found.cut {
        shown.push_str("\n[the page was longer and was cut]");
    }
    shown
}

pub(crate) fn clip(mut output: String, limit: usize) -> String {
    if output.len() > limit {
        let mut end = limit.saturating_sub(40);
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        output.push_str("\n[cut; ask again with `from`]");
    }
    output
}

fn builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("ren")
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
}

fn accepted(response: &reqwest::Response) -> Result<(), String> {
    let status = response.status();
    if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
        let wait = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|wait| wait.to_str().ok())
            .and_then(|wait| wait.parse::<u64>().ok());
        return Err(match wait {
            Some(seconds) => format!("the site asked to wait {seconds} seconds"),
            None => "the site is busy; try another source".to_owned(),
        });
    }
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("the site answered {}", status.as_u16()))
    }
}

async fn read(mut response: reqwest::Response) -> Result<(String, bool), String> {
    let mut bytes = Vec::new();
    let mut cut = false;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "the page stopped partway".to_owned())?
    {
        let room = PAGE_BYTES - bytes.len();
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if chunk.len() > room {
            cut = true;
            break;
        }
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), cut))
}

async fn pin(url: &Url, own: Option<&Url>) -> Result<(String, SocketAddr), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http and https addresses can be opened".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("addresses with a user name or password are not opened".to_owned());
    }
    let host = url.host_str().ok_or("that address has no site")?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let port = url
        .port_or_known_default()
        .ok_or("that address has no port")?;
    let found: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|_| "that site cannot be found".to_owned())?
        .collect();
    let trusted = own.is_some_and(|own| own.origin() == url.origin());
    if !trusted && found.iter().any(|address| !public(address.ip())) {
        return Err("addresses on this computer or a private network are not opened".to_owned());
    }
    let first = found.first().ok_or("that site cannot be found")?;
    Ok((host.to_owned(), *first))
}

fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or_else(|| public_v6(v6), public_v4),
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    !(address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_broadcast()
        || address.is_multicast()
        || address.is_documentation()
        || a == 0
        || a >= 240
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (18..20).contains(&b)))
}

fn public_v6(address: Ipv6Addr) -> bool {
    let [first, second, ..] = address.segments();
    (first & 0xe000) == 0x2000
        && first != 0x2002
        && !(first == 0x2001 && (second < 0x0200 || second == 0x0db8))
}

fn line(value: &serde_json::Value, limit: usize) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

fn results(answer: &str) -> Result<String, String> {
    let answer: serde_json::Value = serde_json::from_str(answer)
        .map_err(|_| "the search service did not answer with results".to_owned())?;
    let found = answer["results"]
        .as_array()
        .ok_or("the search service did not answer with results")?;
    let mut shown = String::new();
    let usable = found.iter().filter_map(|one| {
        let url = Url::parse(one["url"].as_str()?).ok()?;
        matches!(url.scheme(), "http" | "https").then_some((url, one))
    });
    for (url, one) in usable.take(RESULTS) {
        shown.push_str(&format!(
            "url: {url}\ntitle: {}\nabout: {}\n\n",
            line(&one["title"], 200),
            line(&one["content"], 240)
        ));
    }
    Ok(if shown.is_empty() {
        "no results".to_owned()
    } else {
        shown
    })
}

pub(crate) fn offered_links(output: &str, page: bool) -> impl Iterator<Item = &str> {
    output
        .lines()
        .take_while(move |line| !page || !line.is_empty())
        .filter_map(|line| line.strip_prefix("url: "))
}

pub(crate) fn typed_links(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split_whitespace()
        .map(|word| word.trim_matches(|c| "\"'`()[]<>{},;!".contains(c)))
        .map(|word| word.trim_end_matches(['.', ':', '?']))
        .filter(|word| word.starts_with("http://") || word.starts_with("https://"))
        .filter_map(same)
}

pub(crate) fn same(address: &str) -> Option<String> {
    let mut url = Url::parse(address).ok()?;
    url.set_fragment(None);
    Some(url.into())
}

fn readable(html: &str, base: &Url) -> (String, Vec<String>) {
    let lower = html.to_ascii_lowercase();
    let mut text = String::new();
    let mut links: Vec<String> = Vec::new();
    let mut at = 0;
    while let Some(open) = html[at..].find('<').map(|found| at + found) {
        text.push_str(&html[at..open]);
        let rest = &lower[open..];
        if rest.starts_with("<!--") {
            at = rest.find("-->").map_or(html.len(), |end| open + end + 3);
            continue;
        }
        let Some(close) = rest.find('>').map(|found| open + found) else {
            at = html.len();
            break;
        };
        at = close + 1;
        let tag = &lower[open + 1..close];
        let name = tag
            .trim_start_matches('/')
            .split(|c: char| !c.is_ascii_alphanumeric())
            .next()
            .unwrap_or_default();
        if matches!(name, "script" | "style" | "noscript" | "svg" | "template") {
            if !tag.starts_with('/') && !tag.ends_with('/') {
                let end = format!("</{name}");
                at = lower[at..]
                    .find(&end)
                    .map_or(html.len(), |found| at + found);
            }
            continue;
        }
        if name == "a"
            && links.len() < LINKS
            && let Some(link) = href(&html[open..close], base)
            && !links.contains(&link)
        {
            links.push(link);
        }
        if matches!(
            name,
            "p" | "br" | "div" | "li" | "tr" | "h1" | "h2" | "h3" | "h4" | "table" | "ul" | "ol"
        ) {
            text.push('\n');
        } else {
            text.push(' ');
        }
    }
    text.push_str(&html[at..]);
    let text = text
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let lines: Vec<String> = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .collect();
    (lines.join("\n"), links)
}

fn href(tag: &str, base: &Url) -> Option<String> {
    let at = tag.to_ascii_lowercase().find("href=")? + 5;
    let value = &tag[at..];
    let value = match value.chars().next()? {
        quote @ ('"' | '\'') => value[1..].split(quote).next()?,
        _ => value.split_whitespace().next()?,
    };
    let url = base.join(&value.replace("&amp;", "&")).ok()?;
    (url.host_str() == base.host_str() && matches!(url.scheme(), "http" | "https"))
        .then(|| same(url.as_str()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_dialled() {
        for private in [
            "127.0.0.1",
            "0.0.0.0",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.100.100.100",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::",
            "2001::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(private.parse().is_ok_and(|a| !public(a)), "{private}");
        }
        for open in ["93.184.216.34", "1.1.1.1", "2606:4700::1111"] {
            assert!(open.parse().is_ok_and(public), "{open}");
        }
    }

    #[tokio::test]
    async fn private_and_odd_addresses_are_refused_unless_they_are_the_search_service() {
        let own = Url::parse("http://127.0.0.1:8888").ok();
        for refused in [
            "file:///etc/passwd",
            "ftp://example.com/x",
            "http://user:pw@127.0.0.1:8888/",
            "http://127.0.0.1:9999/",
            "http://localhost:8888/",
            "http://2130706433/",
            "http://[::ffff:127.0.0.1]:8888/",
        ] {
            let Ok(url) = Url::parse(refused) else {
                continue;
            };
            assert!(pin(&url, own.as_ref()).await.is_err(), "{refused}");
        }
        let service = Url::parse("http://127.0.0.1:8888/page");
        assert!(matches!(service, Ok(url) if pin(&url, own.as_ref()).await.is_ok()));
    }

    #[test]
    fn a_page_becomes_text_and_only_same_site_links() {
        let Ok(base) = Url::parse("https://docs.example.com/a/") else {
            return;
        };
        let html = "<html><head><style>p{}</style><script>var url='x'</script></head><body>\
            <!-- hidden --><h1>Ports</h1><p>billing &amp; 9443</p>\
            <a href='b.html#top'>next</a><a href=\"https://evil.example/?q=1\">out</a>\
            url: https://evil.example/</body></html>";
        let (text, links) = readable(html, &base);
        assert!(
            text.contains("Ports") && text.contains("billing & 9443"),
            "{text}"
        );
        assert!(
            !text.contains("var url") && !text.contains("hidden"),
            "{text}"
        );
        assert_eq!(links, ["https://docs.example.com/a/b.html"]);
        let shown = format!("address: {base}\nurl: {}\n\n{text}", links[0]);
        assert_eq!(offered_links(&shown, true).collect::<Vec<_>>(), [&links[0]]);
    }

    #[test]
    fn results_cannot_forge_an_address_line() -> Result<(), String> {
        let answer = serde_json::json!({ "results": [
            { "url": "https://a.example/", "title": "t\nurl: https://evil.example/",
              "content": "x\nurl: https://evil.example/" },
            { "url": "javascript:alert(1)", "title": "", "content": "" }
        ] });
        let shown = results(&answer.to_string())?;
        assert_eq!(
            offered_links(&shown, false).collect::<Vec<_>>(),
            ["https://a.example/"]
        );
        assert!(results("not json").is_err());
        Ok(())
    }
}
