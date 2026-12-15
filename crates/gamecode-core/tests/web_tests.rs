use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;

use gamecode_core::web::{WebClient, WebEndpoints};
use gamecode_core::{FetchOptions, SearchOptions};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

struct KeyGuard;
impl Drop for KeyGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("SERPER_API_KEY") }
    }
}

fn responses(
    items: Vec<(u16, &'static str, String)>,
) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let addr = listener.local_addr().expect("mock addr");
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        for (status, content_type, body) in items {
            let (mut stream, _) = listener.accept().expect("accept");
            let request = read_request(&mut stream);
            let _ = tx.send(request);
            let reason = if status == 200 { "OK" } else { "ERROR" };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).expect("write");
        }
    });
    (format!("http://{addr}"), rx, handle)
}

fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut content_length = 0usize;
    let mut header_end = 0usize;
    loop {
        let n = stream.read(&mut chunk).expect("read request");
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        if header_end == 0
            && let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = pos + 4;
            let headers = String::from_utf8_lossy(&data[..pos]);
            content_length = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse().ok())
                })
                .unwrap_or(0);
        }
        if header_end > 0 && data.len() >= header_end + content_length {
            break;
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

fn endpoints(base: &str) -> WebEndpoints {
    WebEndpoints {
        serper_search: format!("{base}/search"),
        ddg_html: format!("{base}/ddg"),
        jina_reader: format!("{base}/jina/"),
    }
}

fn options(source: &str) -> SearchOptions {
    SearchOptions {
        query: "gc web".into(),
        max_results: 8,
        source: Some(source.into()),
        site: None,
        freshness: None,
    }
}

#[tokio::test]
async fn serper_keyed_search_returns_structured_results() {
    let _env = ENV_LOCK.lock().await;
    unsafe { std::env::set_var("SERPER_API_KEY", "test-secret") };
    let _cleanup = KeyGuard;

    let (base, requests, server) = responses(vec![(
        200,
        "application/json",
        r#"{"searchParameters":{"q":"gc web"},"organic":[{"title":"Gamecode","link":"https://example.test/gc","snippet":"Native web search"}]}"#
            .into(),
    )]);
    let response = WebClient::with_endpoints(endpoints(&base))
        .unwrap()
        .search(options("auto"), CancellationToken::new())
        .await
        .expect("serper search");
    assert_eq!(response.provider, "serper");
    assert_eq!(response.count, 1);
    assert_eq!(response.results[0].url, "https://example.test/gc");

    let request = requests.recv().unwrap();
    assert!(
        request.contains("X-API-KEY: test-secret") || request.contains("x-api-key: test-secret")
    );
    assert!(request.contains("\"q\":\"gc web\""));
    server.join().unwrap();
}

#[tokio::test]
async fn serper_failure_falls_back_to_ddg_without_masking_event() {
    let _env = ENV_LOCK.lock().await;
    unsafe { std::env::set_var("SERPER_API_KEY", "test-secret") };
    let _cleanup = KeyGuard;

    let ddg = r#"<a class="result__a" href="https://example.test/fallback">Fallback result</a>
<a class="result__snippet">DDG snippet</a>"#;
    let (base, _requests, server) = responses(vec![
        (429, "application/json", "{}".into()),
        (200, "text/html", ddg.into()),
    ]);
    let response = WebClient::with_endpoints(endpoints(&base))
        .unwrap()
        .search(options("auto"), CancellationToken::new())
        .await
        .expect("fallback search");
    assert_eq!(response.provider, "ddg");
    assert_eq!(response.count, 1);
    assert_eq!(response.results[0].title, "Fallback result");
    assert!(response.events.iter().any(|e| e.contains("429")));
    assert!(
        response
            .events
            .iter()
            .any(|e| e.contains("provider_fallback"))
    );
    server.join().unwrap();
}

#[tokio::test]
async fn missing_serper_key_is_an_error_for_google_source() {
    let _env = ENV_LOCK.lock().await;
    unsafe { std::env::remove_var("SERPER_API_KEY") };

    let err = WebClient::new()
        .unwrap()
        .search(options("google"), CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.kind, "auth");
    assert!(err.message.contains("SERPER_API_KEY"));
}

#[tokio::test]
async fn fetch_reads_html_and_proxies_bot_challenges_once() {
    let (base, _requests, server) = responses(vec![
        (403, "text/html", "<html>Access Denied</html>".into()),
        (
            200,
            "text/html",
            "<html><script>bad()</script><article><h1>Hello</h1><p>Readable &amp; useful</p></article></html>"
                .into(),
        ),
    ]);
    let response = WebClient::with_endpoints(endpoints(&base))
        .unwrap()
        .fetch(
            FetchOptions {
                url: format!("{base}/article"),
                max_chars: 12_000,
                proxy: Some("auto".into()),
            },
            CancellationToken::new(),
        )
        .await
        .expect("proxy fetch");
    assert!(response.proxied);
    assert_eq!(response.origin_status, Some(403));
    assert!(response.text.contains("Hello"));
    assert!(response.text.contains("Readable & useful"));
    assert!(!response.text.contains("bad()"));
    assert!(response.events[0].contains("PROXY") || response.events[0].contains("fetch_proxied"));
    server.join().unwrap();
}
