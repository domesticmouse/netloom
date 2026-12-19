//! Offline integration tests for Issue #4 (`netloom parts search`, `netloom parts datasheet`).
//!
//! Uses a local loopback `TcpListener` serving recorded/mocked JLCPCB, `jlcsearch`, and
//! datasheet PDF HTTP responses so every test runs 100% offline in CI.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use netloom_core::error::ErrorCode;
use netloom_core::model::AssemblyBucket;
use netloom_core::protocol::{ExecutionMode, PartsLibraryClass, Response, ResponseData};
use tempfile::TempDir;

fn netloom_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_netloom"))
}

struct MockResponse {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl MockResponse {
    fn json(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            body: body.into().into_bytes(),
        }
    }

    fn pdf(body: &[u8]) -> Self {
        Self {
            status: 200,
            content_type: "application/pdf",
            body: body.to_vec(),
        }
    }

    fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain",
            body: body.into().into_bytes(),
        }
    }
}

struct MockServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
}

impl MockServer {
    fn start<F>(max_requests: usize, handler: F) -> Self
    where
        F: Fn(&str, &str) -> MockResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
        let addr = listener.local_addr().expect("local addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);

        thread::spawn(move || {
            for _ in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                hits_bg.fetch_add(1, Ordering::SeqCst);

                let (method, path) = read_http_request(&mut stream);

                let resp = handler(&method, &path);
                let reason = match resp.status {
                    200 => "OK",
                    404 => "Not Found",
                    429 => "Too Many Requests",
                    503 => "Service Unavailable",
                    _ => "Error",
                };
                let header = format!(
                    "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status,
                    reason,
                    resp.content_type,
                    resp.body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&resp.body);
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            hits,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn hit_count(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

fn read_http_request(stream: &mut std::net::TcpStream) -> (String, String) {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break None,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(pos + 4);
                }
            }
        }
    };

    if let Some(body_start) = header_end {
        let headers = String::from_utf8_lossy(&raw[..body_start]);
        let content_length: usize = headers
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| val.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_length {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => raw.extend_from_slice(&chunk[..n]),
            }
        }
    }

    let req = String::from_utf8_lossy(&raw);
    let first_line = req.lines().next().unwrap_or("");
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_owned();
    let path = parts.next().unwrap_or("/").to_owned();
    (method, path)
}

fn recorded_jlcpcb_catalog(pdf_url: &str) -> String {
    format!(
        r#"{{
  "code": 200,
  "data": {{
    "componentPageInfo": {{
      "list": [
        {{
          "componentCode": "C6972",
          "componentModelEn": "TL074CDR",
          "componentBrandEn": "Texas Instruments",
          "componentSpecificationEn": "SOIC-14",
          "componentLibraryType": "expand",
          "preferredComponentFlag": false,
          "stockCount": 14250,
          "componentPrices": [{{"productPrice": 0.3125}}],
          "dataManualUrl": "{pdf_url}",
          "describe": "Quad Low-Noise JFET-Input Op-Amp SOIC-14"
        }},
        {{
          "componentCode": "C25804",
          "componentModelEn": "0603WAF1002T5E",
          "componentBrandEn": "UNI-ROYAL",
          "componentSpecificationEn": "0603",
          "componentLibraryType": "base",
          "preferredComponentFlag": false,
          "stockCount": 985000,
          "componentPrices": [{{"productPrice": 0.0011}}],
          "dataManualUrl": "{pdf_url}",
          "describe": "10kOhm 1% 100mW 0603 Chip Resistor"
        }},
        {{
          "componentCode": "C14663",
          "componentModelEn": "CL10B104KB8NNNC",
          "componentBrandEn": "Samsung Electro-Mechanics",
          "componentSpecificationEn": "0603",
          "componentLibraryType": "base",
          "preferredComponentFlag": false,
          "stockCount": 612000,
          "componentPrices": [{{"productPrice": 0.0034}}],
          "dataManualUrl": "",
          "describe": "100nF 50V X7R 0603 MLCC"
        }}
      ]
    }}
  }}
}}"#
    )
}

#[test]
fn cli_parts_search_filters_basic_only_and_limit_across_presets_and_formats() {
    let server = MockServer::start(8, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            MockResponse::json(
                200,
                recorded_jlcpcb_catalog("https://datasheet.lcsc.com/C6972.pdf"),
            )
        } else {
            MockResponse::text(404, "not found")
        }
    });

    // 1. Default JSON search returns all 3 matches
    let out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "TL074"])
        .output()
        .expect("run parts search json");
    assert!(
        out.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse search response");
    assert!(resp.ok);
    assert_eq!(resp.meta.mode, ExecutionMode::Headless);
    let Some(ResponseData::PartsSearch(res)) = resp.data else {
        panic!("expected PartsSearch payload");
    };
    assert_eq!(res.provider, "jlcpcb");
    assert!(!res.basic_only);
    assert_eq!(res.matches.len(), 3);
    assert_eq!(res.matches[0].lcsc, "C6972");
    assert_eq!(res.matches[0].library_class, PartsLibraryClass::Extended);
    assert_eq!(res.matches[0].assembly_bucket, AssemblyBucket::ExtendedSmd);
    assert_eq!(res.matches[1].lcsc, "C25804");
    assert_eq!(res.matches[1].library_class, PartsLibraryClass::Basic);
    assert_eq!(res.matches[1].assembly_bucket, AssemblyBucket::BasicSmd);

    // 2. `--basic-only --limit 1` filters to Basic tier and caps at 1 match
    let filtered = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "search",
            "0603",
            "--basic-only",
            "--limit",
            "1",
        ])
        .output()
        .expect("run filtered parts search");
    assert!(filtered.status.success());
    let filtered_resp: Response =
        serde_json::from_slice(&filtered.stdout).expect("parse filtered response");
    let Some(ResponseData::PartsSearch(fres)) = filtered_resp.data else {
        panic!("expected PartsSearch payload");
    };
    assert!(fres.basic_only);
    assert_eq!(fres.limit, 1);
    assert_eq!(fres.matches.len(), 1);
    assert_eq!(fres.matches[0].lcsc, "C25804");
    assert_eq!(fres.matches[0].library_class, PartsLibraryClass::Basic);
}

#[test]
fn cli_parts_search_renders_human_agent_and_jsonl_formats() {
    let server = MockServer::start(4, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            MockResponse::json(
                200,
                recorded_jlcpcb_catalog("https://datasheet.lcsc.com/C6972.pdf"),
            )
        } else {
            MockResponse::text(404, "not found")
        }
    });

    let human = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-preset",
            "human",
            "--output-format",
            "text",
            "parts",
            "search",
            "TL074",
            "--limit",
            "2",
        ])
        .output()
        .expect("run human text search");
    assert!(human.status.success());
    let human_str = String::from_utf8(human.stdout).expect("utf8");
    assert!(human_str.contains("C6972"));
    assert!(human_str.contains("TL074CDR"));
    assert!(human_str.contains("Texas Instruments"));

    let agent = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-preset",
            "agent",
            "--output-format",
            "text",
            "parts",
            "search",
            "TL074",
            "--limit",
            "2",
        ])
        .output()
        .expect("run agent text search");
    assert!(agent.status.success());
    let agent_str = String::from_utf8(agent.stdout).expect("utf8");
    assert!(agent_str.starts_with("query=TL074 provider=jlcpcb matches=2"));
    assert!(agent_str.contains("C6972"));

    let jsonl = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "jsonl",
            "parts",
            "search",
            "TL074",
            "--limit",
            "2",
        ])
        .output()
        .expect("run jsonl search");
    assert!(jsonl.status.success());
    let lines: Vec<serde_json::Value> = String::from_utf8(jsonl.stdout)
        .expect("utf8")
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl"))
        .collect();
    assert_eq!(
        lines.len(),
        4,
        "expected meta + parts_search + 2 part lines"
    );
    assert_eq!(lines[0]["kind"], "meta");
    assert_eq!(lines[1]["kind"], "parts_search");
    assert_eq!(lines[2]["kind"], "part");
    assert_eq!(lines[2]["data"]["lcsc"], "C6972");
}

#[test]
fn cli_parts_search_falls_back_to_jlcsearch_when_jlcpcb_fails() {
    let server = MockServer::start(4, |_method, path| {
        if path.starts_with("/jlcpcb") {
            MockResponse::text(503, "upstream maintenance")
        } else if path.starts_with("/jlcsearch") {
            MockResponse::json(
                200,
                r#"{
  "components": [
    {
      "lcsc": 6972,
      "mfr": "TL074CDR",
      "package": "SOIC-14",
      "is_basic": false,
      "is_preferred": true,
      "stock": 5000,
      "price": 0.29,
      "description": "Quad JFET Op-Amp",
      "extra": "{\"manufacturer\":{\"name\":\"Texas Instruments\"},\"datasheet\":{\"pdf\":\"https://datasheet.lcsc.com/C6972.pdf\"}}"
    }
  ]
}"#,
            )
        } else {
            MockResponse::text(404, "not found")
        }
    });

    let out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "TL074"])
        .output()
        .expect("run fallback search");
    assert!(out.status.success());
    let resp: Response = serde_json::from_slice(&out.stdout).expect("parse fallback json");
    assert!(resp.ok);
    let Some(ResponseData::PartsSearch(res)) = resp.data else {
        panic!("expected PartsSearch");
    };
    assert_eq!(res.provider, "jlcsearch");
    assert_eq!(res.matches.len(), 1);
    assert_eq!(res.matches[0].lcsc, "C6972");
    assert_eq!(
        res.matches[0].manufacturer.as_deref(),
        Some("Texas Instruments")
    );
    assert_eq!(
        res.matches[0].library_class,
        PartsLibraryClass::PreferredExtended
    );
    assert_eq!(
        res.matches[0].datasheet_url.as_deref(),
        Some("https://datasheet.lcsc.com/C6972.pdf")
    );
}

#[test]
fn cli_parts_datasheet_downloads_atomically_and_reuses_valid_local_cache() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");
    let fake_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";

    let server_holder = Arc::new(std::sync::Mutex::new(String::new()));
    let pdf_url_ref = Arc::clone(&server_holder);
    let server = MockServer::start(6, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let pdf_url = pdf_url_ref.lock().unwrap().clone();
            MockResponse::json(200, recorded_jlcpcb_catalog(&pdf_url))
        } else if path == "/pdf/C6972.pdf" {
            MockResponse::pdf(fake_pdf)
        } else {
            MockResponse::text(404, "not found")
        }
    });
    *server_holder.lock().unwrap() = server.url("/pdf/C6972.pdf");

    // 1. First fetch downloads from mock server and writes atomically
    let first = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "c6972",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run parts datasheet");
    assert!(
        first.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    let resp1: Response = serde_json::from_slice(&first.stdout).expect("parse datasheet json");
    assert!(resp1.ok);
    let Some(ResponseData::PartsDatasheet(ds1)) = resp1.data else {
        panic!("expected PartsDatasheet payload");
    };
    assert_eq!(ds1.lcsc, "C6972");
    assert!(!ds1.cached);
    assert_eq!(
        ds1.datasheet_url.as_deref(),
        Some(server.url("/pdf/C6972.pdf").as_str())
    );
    let expected_path = out_dir.join("C6972.pdf");
    assert_eq!(ds1.datasheet_path, expected_path.to_string_lossy());
    assert_eq!(fs::read(&expected_path).expect("read cached pdf"), fake_pdf);
    let hits_after_first = server.hit_count();
    assert_eq!(hits_after_first, 2, "expected 1 catalog lookup + 1 PDF GET");

    // 2. Second fetch reuses cached valid PDF offline with 0 HTTP requests
    let second = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", "http://127.0.0.1:1/unreachable")
        .env(
            "NETLOOM_JLCSEARCH_API_URL",
            "http://127.0.0.1:1/unreachable",
        )
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C6972",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run cached parts datasheet");
    assert!(second.status.success());
    let resp2: Response = serde_json::from_slice(&second.stdout).expect("parse cached json");
    assert!(resp2.ok);
    let Some(ResponseData::PartsDatasheet(ds2)) = resp2.data else {
        panic!("expected PartsDatasheet payload");
    };
    assert_eq!(ds2.lcsc, "C6972");
    assert!(ds2.cached);
    assert_eq!(ds2.datasheet_path, expected_path.to_string_lossy());
    assert_eq!(
        server.hit_count(),
        hits_after_first,
        "must not hit network on cache hit"
    );

    assert_cached_datasheet_agent_text(&out_dir);
    assert_corrupt_cache_is_atomically_replaced(&server, &out_dir, &expected_path, fake_pdf);
}

fn assert_cached_datasheet_agent_text(out_dir: &std::path::Path) {
    let agent_ds = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", "http://127.0.0.1:1/unreachable")
        .env(
            "NETLOOM_JLCSEARCH_API_URL",
            "http://127.0.0.1:1/unreachable",
        )
        .args([
            "--output-preset",
            "agent",
            "--output-format",
            "text",
            "parts",
            "datasheet",
            "C6972",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run cached datasheet agent text");
    assert!(agent_ds.status.success());
    let agent_ds_str = String::from_utf8(agent_ds.stdout).expect("utf8");
    assert!(agent_ds_str.contains("lcsc=C6972"));
    assert!(agent_ds_str.contains("cached=true"));
}

fn assert_corrupt_cache_is_atomically_replaced(
    server: &MockServer,
    out_dir: &std::path::Path,
    expected_path: &std::path::Path,
    fake_pdf: &[u8],
) {
    fs::write(expected_path, b"<html>corrupt</html>").expect("write corrupt cache");
    let third = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C6972",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run datasheet refresh over corrupt cache");
    assert!(third.status.success());
    let resp3: Response = serde_json::from_slice(&third.stdout).expect("parse refresh json");
    let Some(ResponseData::PartsDatasheet(ds3)) = resp3.data else {
        panic!("expected PartsDatasheet payload");
    };
    assert!(!ds3.cached);
    assert_eq!(
        fs::read(expected_path).expect("read replaced pdf"),
        fake_pdf
    );
}

#[test]
fn cli_parts_returns_structured_domain_errors_for_rate_limits_missing_datasheets_and_bad_input() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");

    // 1. Rate limit (HTTP 429) -> ErrorCode::RateLimited
    let rl_server = MockServer::start(4, |_method, _path| {
        MockResponse::text(429, "rate limit exceeded")
    });
    let rl_out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", rl_server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", rl_server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "TL074"])
        .output()
        .expect("run rate-limited search");
    assert!(!rl_out.status.success());
    let rl_resp: Response = serde_json::from_slice(&rl_out.stdout).expect("parse 429 json");
    assert!(!rl_resp.ok);
    assert_eq!(
        rl_resp.error.as_ref().expect("error").code,
        ErrorCode::RateLimited
    );

    // 2. Missing datasheet URL (C14663 has empty dataManualUrl) -> ErrorCode::NotFound
    let ds_server = MockServer::start(4, |_method, path| {
        if path.starts_with("/jlcpcb") {
            MockResponse::json(
                200,
                recorded_jlcpcb_catalog("https://datasheet.lcsc.com/C6972.pdf"),
            )
        } else {
            MockResponse::text(404, "not found")
        }
    });
    let missing_ds = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", ds_server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", ds_server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C14663",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run missing datasheet");
    assert!(!missing_ds.status.success());
    let missing_resp: Response =
        serde_json::from_slice(&missing_ds.stdout).expect("parse missing datasheet json");
    assert!(!missing_resp.ok);
    assert_eq!(
        missing_resp.error.as_ref().expect("error").code,
        ErrorCode::NotFound
    );
}

#[test]
fn cli_parts_rejects_invalid_inputs_and_non_pdf_responses() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");

    // 1. Invalid LCSC ID / path traversal -> ErrorCode::Validation (no network call needed)
    for bad_id in ["not-an-lcsc", "../C6972", "C", "12345"] {
        let bad_out = netloom_bin()
            .args([
                "--output-format",
                "json",
                "parts",
                "datasheet",
                bad_id,
                "--out-dir",
                out_dir.to_str().unwrap(),
            ])
            .output()
            .expect("run invalid lcsc");
        assert!(!bad_out.status.success(), "bad_id={bad_id} must fail");
        let bad_resp: Response = serde_json::from_slice(&bad_out.stdout).expect("parse bad json");
        assert!(!bad_resp.ok);
        assert_eq!(
            bad_resp.error.as_ref().expect("error").code,
            ErrorCode::Validation
        );
    }

    // 4. Non-PDF response body -> ErrorCode::Network (must not leave corrupt file behind)
    let html_holder = Arc::new(std::sync::Mutex::new(String::new()));
    let html_url_ref = Arc::clone(&html_holder);
    let html_server = MockServer::start(4, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let url = html_url_ref.lock().unwrap().clone();
            MockResponse::json(200, recorded_jlcpcb_catalog(&url))
        } else {
            MockResponse::text(200, "<html>error page</html>")
        }
    });
    *html_holder.lock().unwrap() = html_server.url("/not-a-pdf");
    let non_pdf = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", html_server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", html_server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C6972",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run non-pdf datasheet");
    assert!(!non_pdf.status.success());
    let non_pdf_resp: Response =
        serde_json::from_slice(&non_pdf.stdout).expect("parse non-pdf json");
    assert!(!non_pdf_resp.ok);
    assert_eq!(
        non_pdf_resp.error.as_ref().expect("error").code,
        ErrorCode::Network
    );
    assert!(
        !out_dir.join("C6972.pdf").exists(),
        "corrupt non-PDF payload must not be persisted to cache"
    );

    // 5. `--limit 0` and blank query -> ErrorCode::Validation
    let zero_limit = netloom_bin()
        .args([
            "--output-format",
            "json",
            "parts",
            "search",
            "TL074",
            "--limit",
            "0",
        ])
        .output()
        .expect("run zero limit search");
    assert!(!zero_limit.status.success());
    let zero_resp: Response = serde_json::from_slice(&zero_limit.stdout).expect("parse zero json");
    assert_eq!(
        zero_resp.error.as_ref().expect("error").code,
        ErrorCode::Validation
    );

    let blank_query = netloom_bin()
        .args(["--output-format", "json", "parts", "search", "   "])
        .output()
        .expect("run blank search");
    assert!(!blank_query.status.success());
    let blank_resp: Response =
        serde_json::from_slice(&blank_query.stdout).expect("parse blank json");
    assert_eq!(
        blank_resp.error.as_ref().expect("error").code,
        ErrorCode::Validation
    );
}

fn recorded_single_part_catalog(
    lcsc: &str,
    data_manual_url: &str,
    oss_url: &str,
    official_url: &str,
) -> String {
    format!(
        r#"{{
  "code": 200,
  "data": {{
    "componentPageInfo": {{
      "list": [
        {{
          "componentCode": "{lcsc}",
          "componentModelEn": "TL074HIDR",
          "componentBrandEn": "Texas Instruments",
          "componentSpecificationEn": "SOIC-14",
          "componentLibraryType": "expand",
          "preferredComponentFlag": false,
          "stockCount": 9523,
          "componentPrices": [{{"productPrice": 0.2665}}],
          "dataManualUrl": "{data_manual_url}",
          "dataManualFileAccessIdUrl": "{oss_url}",
          "dataManualOfficialLink": "{official_url}",
          "describe": "Quad FET Input Amplifier SOIC-14"
        }}
      ]
    }}
  }}
}}"#
    )
}

#[test]
fn cli_parts_datasheet_prefers_jlcpcb_oss_url_and_preserves_canonical_datasheet_url() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");
    let fake_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";

    let base_holder = Arc::new(std::sync::Mutex::new(String::new()));
    let base_ref = Arc::clone(&base_holder);
    let lcsc_hits = Arc::new(AtomicUsize::new(0));
    let lcsc_hits_bg = Arc::clone(&lcsc_hits);

    let server = MockServer::start(8, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let base = base_ref.lock().unwrap().clone();
            MockResponse::json(
                200,
                recorded_single_part_catalog(
                    "C2878713",
                    &format!("{base}/lcsc/C2878713.pdf"),
                    &format!(
                        "{base}/oss/C2878713.pdf?x-oss-expires=1800&x-oss-security-token=EPHEMERAL_SECRET"
                    ),
                    &format!("{base}/official/tl074a.pdf"),
                ),
            )
        } else if path.starts_with("/oss/C2878713.pdf") {
            MockResponse {
                status: 200,
                content_type: "application/octet-stream",
                body: fake_pdf.to_vec(),
            }
        } else if path == "/lcsc/C2878713.pdf" {
            lcsc_hits_bg.fetch_add(1, Ordering::SeqCst);
            MockResponse {
                status: 200,
                content_type: "text/html;charset=ISO-8859-1",
                body: b"<html><body>Akamai interstitial</body></html>".to_vec(),
            }
        } else {
            MockResponse::text(404, "not found")
        }
    });
    *base_holder.lock().unwrap() = server.base_url.clone();

    let search_out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "C2878713"])
        .output()
        .expect("run parts search");
    assert!(search_out.status.success());
    let search_resp: Response = serde_json::from_slice(&search_out.stdout).expect("parse search");
    let Some(ResponseData::PartsSearch(sres)) = search_resp.data else {
        panic!("expected PartsSearch payload");
    };
    assert_eq!(
        sres.matches[0].datasheet_url.as_deref(),
        Some(server.url("/lcsc/C2878713.pdf").as_str())
    );

    let ds_out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C2878713",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run parts datasheet");
    assert!(ds_out.status.success());
    let ds_resp: Response = serde_json::from_slice(&ds_out.stdout).expect("parse datasheet");
    let Some(ResponseData::PartsDatasheet(ds)) = ds_resp.data else {
        panic!("expected PartsDatasheet payload");
    };
    assert_eq!(ds.lcsc, "C2878713");
    assert!(!ds.cached);
    assert_eq!(
        ds.datasheet_url.as_deref(),
        Some(server.url("/lcsc/C2878713.pdf").as_str())
    );
    assert_eq!(fs::read(out_dir.join("C2878713.pdf")).unwrap(), fake_pdf);
    assert_eq!(lcsc_hits.load(Ordering::SeqCst), 0);
}

#[test]
fn cli_parts_datasheet_falls_back_to_official_link_when_oss_and_lcsc_fail() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");
    let fake_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n";

    let base_holder = Arc::new(std::sync::Mutex::new(String::new()));
    let base_ref = Arc::clone(&base_holder);
    let server = MockServer::start(6, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let base = base_ref.lock().unwrap().clone();
            MockResponse::json(
                200,
                recorded_single_part_catalog(
                    "C2878713",
                    &format!("{base}/lcsc/C2878713.pdf"),
                    &format!("{base}/oss/C2878713.pdf?x-oss-security-token=SECRET"),
                    &format!("{base}/official/tl074a.pdf"),
                ),
            )
        } else if path.starts_with("/oss/") {
            MockResponse::text(404, "expired")
        } else if path.starts_with("/lcsc/") {
            MockResponse {
                status: 200,
                content_type: "text/html;charset=ISO-8859-1",
                body: b"<html>stub</html>".to_vec(),
            }
        } else if path == "/official/tl074a.pdf" {
            MockResponse::pdf(fake_pdf)
        } else {
            MockResponse::text(404, "not found")
        }
    });
    *base_holder.lock().unwrap() = server.base_url.clone();

    let fallback_out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C2878713",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run fallback datasheet");
    assert!(fallback_out.status.success());
    assert_eq!(fs::read(out_dir.join("C2878713.pdf")).unwrap(), fake_pdf);
}

#[test]
fn cli_parts_datasheet_surfaces_html_error_diagnostics_and_redacts_oss_token() {
    let dir = TempDir::new().expect("temp dir");
    let out_dir = dir.path().join("datasheets");

    let base_holder = Arc::new(std::sync::Mutex::new(String::new()));
    let base_ref = Arc::clone(&base_holder);
    let html_server = MockServer::start(6, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let base = base_ref.lock().unwrap().clone();
            MockResponse::json(
                200,
                recorded_single_part_catalog(
                    "C81598",
                    &format!("{base}/lcsc/C81598.pdf"),
                    &format!("{base}/oss/C81598.pdf?x-oss-security-token=TOPSECRET_TOKEN"),
                    "",
                ),
            )
        } else {
            MockResponse {
                status: 200,
                content_type: "text/html;charset=ISO-8859-1",
                body: b"<html>interstitial</html>".to_vec(),
            }
        }
    });
    *base_holder.lock().unwrap() = html_server.base_url.clone();

    let fail_out = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", html_server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", html_server.url("/jlcsearch"))
        .args([
            "--output-format",
            "json",
            "parts",
            "datasheet",
            "C81598",
            "--out-dir",
            out_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run failing html datasheet");
    assert!(!fail_out.status.success());
    let fail_resp: Response = serde_json::from_slice(&fail_out.stdout).expect("parse fail json");
    let err = fail_resp.error.as_ref().expect("error payload");
    assert_eq!(err.code, ErrorCode::Network);
    assert!(err.message.contains("text/html;charset=ISO-8859-1"));
    assert!(err.message.contains(&html_server.url("/lcsc/C81598.pdf")));
    assert!(
        err.message
            .contains(&out_dir.join("C81598.pdf").display().to_string())
    );
    assert!(!err.message.contains("TOPSECRET_TOKEN"));
    assert!(!out_dir.join("C81598.pdf").exists());
}

#[test]
fn cli_parts_search_falls_back_to_jlcsearch_on_jlcpcb_http_200_error_envelopes() {
    let jlcsearch_hits = Arc::new(AtomicUsize::new(0));
    let jlcsearch_hits_bg = Arc::clone(&jlcsearch_hits);
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_bg = Arc::clone(&mode);

    let server = MockServer::start(8, move |_method, path| {
        if path.starts_with("/jlcpcb") {
            let current = mode_bg.load(Ordering::SeqCst);
            if current == 0 {
                MockResponse::json(
                    200,
                    r#"{"code": 429, "message": "rate limited"}"#.to_owned(),
                )
            } else {
                MockResponse::json(200, r#"{"code": 200, "data": null}"#.to_owned())
            }
        } else if path.starts_with("/jlcsearch") {
            jlcsearch_hits_bg.fetch_add(1, Ordering::SeqCst);
            MockResponse::json(
                200,
                r#"{"components": [{"lcsc": 25804, "mfr": "RC0603FR-0710KL", "package": "0603", "basic": 1, "stock": 50000, "price": 0.002, "description": "10k 1%"}]}"#
                    .to_owned(),
            )
        } else {
            MockResponse::text(404, "not found")
        }
    });

    // 1. HTTP-200 {"code": 429} triggers jlcsearch fallback.
    let out1 = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "10k 0603"])
        .output()
        .expect("run parts search on HTTP 200 code 429");
    assert!(out1.status.success());
    let resp1: Response = serde_json::from_slice(&out1.stdout).expect("parse resp1");
    assert!(resp1.ok);
    let Some(ResponseData::PartsSearch(search1)) = resp1.data else {
        panic!("expected PartsSearch");
    };
    assert_eq!(search1.provider, "jlcsearch");
    assert_eq!(search1.matches.len(), 1);
    assert_eq!(search1.matches[0].lcsc, "C25804");

    // 2. HTTP-200 {"code": 200, "data": null} (missing componentPageInfo) triggers jlcsearch fallback.
    mode.store(1, Ordering::SeqCst);
    let out2 = netloom_bin()
        .env("NETLOOM_JLCPCB_API_URL", server.url("/jlcpcb"))
        .env("NETLOOM_JLCSEARCH_API_URL", server.url("/jlcsearch"))
        .args(["--output-format", "json", "parts", "search", "10k 0603"])
        .output()
        .expect("run parts search on missing componentPageInfo");
    assert!(out2.status.success());
    let resp2: Response = serde_json::from_slice(&out2.stdout).expect("parse resp2");
    assert!(resp2.ok);
    let Some(ResponseData::PartsSearch(search2)) = resp2.data else {
        panic!("expected PartsSearch");
    };
    assert_eq!(search2.provider, "jlcsearch");
    assert_eq!(jlcsearch_hits.load(Ordering::SeqCst), 2);
}
