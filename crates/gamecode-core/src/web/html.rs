pub(crate) fn unescape_html(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#0?39;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

pub(crate) fn html_to_text(html: &str) -> String {
    let without_scripts = strip_elements(html, "script");
    let without_styles = strip_elements(&without_scripts, "style");
    let without_noscript = strip_elements(&without_styles, "noscript");
    let mut text = without_noscript;
    for tag in [
        "p",
        "div",
        "section",
        "article",
        "header",
        "footer",
        "li",
        "ul",
        "ol",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "tr",
        "table",
        "blockquote",
        "pre",
        "br",
    ] {
        text = replace_case_insensitive(&text, &format!("</{tag}>"), "\n");
    }
    text = replace_case_insensitive(&text, "<br>", "\n");
    text = replace_case_insensitive(&text, "<br/>", "\n");
    text = replace_case_insensitive(&text, "<br />", "\n");
    text = strip_tags(&text);
    let unescaped = unescape_html(&text);
    let mut lines = Vec::new();
    for line in unescaped.lines() {
        let clean = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if !clean.is_empty() {
            lines.push(clean);
        }
    }
    lines.join("\n")
}

pub(crate) fn challenge_signature(body: &str, status: u16) -> Option<String> {
    if matches!(status, 403 | 429 | 503) {
        return Some(format!("HTTP {status}"));
    }
    let lower = body.to_ascii_lowercase();
    for needle in [
        "just a moment",
        "enable javascript and cookies",
        "access denied",
        "cf-browser-verification",
        "complete the following challenge",
    ] {
        if lower.contains(needle) {
            return Some(format!("body: {needle}"));
        }
    }
    None
}

fn strip_elements(input: &str, tag: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut pos = 0;
    while let Some(start) = lower[pos..].find(&open).map(|i| pos + i) {
        out.push_str(&input[pos..start]);
        let Some(end) = lower[start..].find(&close).map(|i| start + i + close.len()) else {
            return out;
        };
        pos = end;
    }
    out.push_str(&input[pos..]);
    out
}

fn replace_case_insensitive(input: &str, needle: &str, replacement: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::new();
    let mut pos = 0;
    while let Some(found) = lower[pos..].find(needle).map(|i| pos + i) {
        out.push_str(&input[pos..found]);
        out.push_str(replacement);
        pos = found + needle.len();
    }
    out.push_str(&input[pos..]);
    out
}

fn strip_tags(input: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for ch in input.chars() {
        match ch {
            '<' => inside = true,
            '>' => {
                inside = false;
                out.push(' ');
            }
            _ if !inside => out.push(ch),
            _ => {}
        }
    }
    out
}
