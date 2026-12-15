use tokio_util::sync::CancellationToken;

use crate::web::html::{html_to_text, unescape_html};
use crate::web::{SearchOptions, SearchResult, WebError, clip, require_success, send_text};

pub(crate) async fn search(
    http: &reqwest::Client,
    options: &SearchOptions,
    endpoint: &str,
    cancel: CancellationToken,
) -> Result<Vec<SearchResult>, WebError> {
    let url = format!("{endpoint}?q={}", urlencoding(&options.query));
    let response = send_text(http.get(url), cancel).await?;
    require_success(&response, false)?;

    let mut links = Vec::new();
    let mut rest = response.body.as_str();
    while let Some(idx) = rest.find("result__a") {
        let start = idx + "result__a".len();
        let anchor_open_end = rest[start..]
            .find('>')
            .map(|i| start + i + 1)
            .unwrap_or(rest.len());
        let anchor_close = rest[anchor_open_end..]
            .find("</a>")
            .map(|i| anchor_open_end + i)
            .unwrap_or(rest.len());
        let open = &rest[idx..anchor_open_end];
        let inner = &rest[anchor_open_end..anchor_close];
        if let Some(href) = attribute(open, "href") {
            links.push((href, html_to_text(inner)));
        }
        rest = &rest[anchor_close..];
    }

    if links.is_empty() {
        if response.body.to_ascii_lowercase().contains("no results")
            || response.body.contains("result--no-results")
        {
            return Ok(Vec::new());
        }
        return Err(WebError::parse(
            "DuckDuckGo returned no parseable results or a zero-result page",
        ));
    }

    let snippets = extract_snippets(&response.body);
    Ok(links
        .into_iter()
        .take(options.max_results)
        .enumerate()
        .map(|(i, (href, title))| SearchResult {
            rank: i + 1,
            title: clip(&title, 500),
            url: unwrap_ddg_url(&href),
            snippet: snippets.get(i).cloned().unwrap_or_default(),
            date: None,
            provider: "ddg".to_string(),
        })
        .collect())
}

fn extract_snippets(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(idx) = rest.find("result__snippet") {
        let start = idx + "result__snippet".len();
        let open_end = rest[start..]
            .find('>')
            .map(|i| start + i + 1)
            .unwrap_or(rest.len());
        let close = rest[open_end..]
            .find("</a>")
            .map(|i| open_end + i)
            .unwrap_or(rest.len());
        out.push(clip(&html_to_text(&rest[open_end..close]), 500));
        rest = &rest[close..];
    }
    out
}

fn attribute(open: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = open.find(&needle)? + needle.len();
    let end = open[start..].find('"')? + start;
    Some(unescape_html(&open[start..end]))
}

fn unwrap_ddg_url(href: &str) -> String {
    if let Some((_, query)) = href.split_once("uddg=") {
        let encoded = query.split('&').next().unwrap_or(query);
        return percent_decode(encoded);
    }
    href.to_string()
}

fn urlencoding(input: &str) -> String {
    let mut out = String::new();
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&input[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
