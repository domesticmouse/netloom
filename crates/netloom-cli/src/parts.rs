//! Network-optional JLCPCB/LCSC catalog search and local datasheet PDF caching.
//!
//! All HTTP transport lives strictly in `netloom-cli`; `netloom-core` remains 100% offline.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use netloom_core::error::ErrorCode;
use netloom_core::protocol::{
    ErrorPayload, ExecutionMode, PartCatalogMatch, PartsDatasheetResult, PartsLibraryClass,
    PartsSearchResult, Response, ResponseData, ResponseMeta,
};
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use thiserror::Error;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Primary JLCPCB SMT parts catalog API endpoint.
pub const DEFAULT_JLCPCB_API_URL: &str =
    "https://jlcpcb.com/api/overseas-pcb-order/v1/shoppingCart/smtGood/selectSmtComponentList/v2";

/// Fallback `jlcsearch` catalog API endpoint.
pub const DEFAULT_JLCSEARCH_API_URL: &str = "https://jlcsearch.tscircuit.com/api/search";

/// Environment variable overriding the primary JLCPCB catalog endpoint (used for offline testing).
pub const ENV_JLCPCB_API_URL: &str = "NETLOOM_JLCPCB_API_URL";

/// Environment variable overriding the fallback `jlcsearch` endpoint (used for offline testing).
pub const ENV_JLCSEARCH_API_URL: &str = "NETLOOM_JLCSEARCH_API_URL";

/// Default maximum number of catalog matches returned by `parts search`.
pub const DEFAULT_SEARCH_LIMIT: usize = 8;

/// Minimum upstream fetch size when client-side filtering (`--basic-only`) is active.
const FILTERED_MIN_FETCH: usize = 50;

/// Global HTTP timeout for catalog and datasheet requests.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum datasheet PDF size accepted (50 MiB).
const MAX_DATASHEET_BYTES: u64 = 50 * 1024 * 1024;

const JLCPCB_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)";
const JLCSEARCH_USER_AGENT: &str = "Mozilla/5.0";
const PDF_MAGIC: &[u8] = b"%PDF-";

/// Endpoint configuration for the JLCPCB/LCSC parts client.
#[derive(Debug, Clone)]
pub struct PartsConfig {
    /// Primary JLCPCB SMT catalog URL.
    pub jlcpcb_api_url: String,
    /// Fallback `jlcsearch` catalog URL.
    pub jlcsearch_api_url: String,
}

impl PartsConfig {
    /// Builds configuration from environment overrides or production defaults.
    pub fn from_env() -> Self {
        let jlcpcb_api_url = std::env::var(ENV_JLCPCB_API_URL)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_JLCPCB_API_URL.to_owned());
        let jlcsearch_api_url = std::env::var(ENV_JLCSEARCH_API_URL)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_JLCSEARCH_API_URL.to_owned());
        Self {
            jlcpcb_api_url,
            jlcsearch_api_url,
        }
    }
}

/// Structured domain errors produced by `parts search` and `parts datasheet`.
#[derive(Debug, Error)]
pub enum PartsError {
    /// Invalid CLI arguments, query, or LCSC part identifier.
    #[error("validation error: {0}")]
    Validation(String),
    /// Upstream catalog or datasheet server returned HTTP 429.
    #[error("rate limited by {provider}: {detail}")]
    RateLimited {
        /// Upstream provider or host label.
        provider: &'static str,
        /// Additional diagnostic detail.
        detail: String,
    },
    /// Part or datasheet was not found.
    #[error("not found: {0}")]
    NotFound(String),
    /// Network transport, HTTP error status, malformed JSON, or invalid PDF response.
    #[error("network error: {0}")]
    Network(String),
    /// Local filesystem I/O failure while reading or atomically writing the datasheet cache.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl PartsError {
    /// Maps this error to its canonical structured `ErrorCode`.
    pub const fn code(&self) -> ErrorCode {
        match self {
            Self::Validation(_) => ErrorCode::Validation,
            Self::RateLimited { .. } => ErrorCode::RateLimited,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Network(_) => ErrorCode::Network,
            Self::Io(_) => ErrorCode::Io,
        }
    }

    /// Converts this error into a protocol `ErrorPayload`.
    pub fn to_payload(&self) -> ErrorPayload {
        ErrorPayload {
            code: self.code(),
            message: self.to_string(),
            expected_revision: None,
            actual_revision: None,
        }
    }
}

/// Synchronous HTTP client for JLCPCB/LCSC catalog search and datasheet caching.
pub struct PartsClient {
    config: PartsConfig,
    agent: ureq::Agent,
}

/// Internal catalog record pairing the public `PartCatalogMatch` with ordered datasheet
/// download candidates (so short-lived presigned URLs are used for downloading without
/// leaking into persisted `sourcing.datasheet_url` fields).
#[derive(Debug)]
struct CatalogEntry {
    catalog_match: PartCatalogMatch,
    datasheet_download_urls: Vec<String>,
}

impl PartsClient {
    /// Creates a new `PartsClient` configured with native OS TLS roots and a global timeout.
    pub fn new(config: PartsConfig) -> Self {
        let tls = TlsConfig::builder()
            .provider(TlsProvider::NativeTls)
            .root_certs(RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .into();
        Self { config, agent }
    }

    /// Executes `netloom parts search <query> [--basic-only] [--limit <n>]`.
    pub fn search(
        &self,
        query: &str,
        basic_only: bool,
        limit: usize,
    ) -> Result<PartsSearchResult, PartsError> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Err(PartsError::Validation(
                "search query must not be empty".to_owned(),
            ));
        }
        if limit == 0 {
            return Err(PartsError::Validation(
                "--limit must be greater than 0".to_owned(),
            ));
        }

        let fetch_limit = if basic_only {
            limit.max(FILTERED_MIN_FETCH)
        } else {
            limit
        };

        let (provider, entries) = self.query_with_fallback(trimmed, fetch_limit)?;
        let mut matches: Vec<PartCatalogMatch> = entries
            .into_iter()
            .map(|entry| entry.catalog_match)
            .collect();
        if basic_only {
            matches.retain(|m| m.library_class == PartsLibraryClass::Basic);
        }
        matches.truncate(limit);

        Ok(PartsSearchResult {
            query: trimmed.to_owned(),
            provider: provider.to_owned(),
            basic_only,
            limit,
            matches,
        })
    }

    /// Executes `netloom parts datasheet <lcsc-id> [--out-dir datasheets]`.
    pub fn fetch_datasheet(
        &self,
        raw_lcsc: &str,
        out_dir: &Path,
    ) -> Result<PartsDatasheetResult, PartsError> {
        let lcsc = normalize_lcsc_id(raw_lcsc)?;
        let target_path = out_dir.join(format!("{lcsc}.pdf"));

        if is_valid_pdf_file(&target_path) {
            return Ok(PartsDatasheetResult {
                lcsc,
                datasheet_path: target_path.to_string_lossy().into_owned(),
                datasheet_url: None,
                cached: true,
            });
        }

        let (_provider, entries) = self.query_with_fallback(&lcsc, 10)?;
        let entry = entries
            .into_iter()
            .find(|e| e.catalog_match.lcsc.eq_ignore_ascii_case(&lcsc))
            .ok_or_else(|| {
                PartsError::NotFound(format!("LCSC part {lcsc} not found in catalog"))
            })?;

        if entry.datasheet_download_urls.is_empty() {
            return Err(PartsError::NotFound(format!(
                "no datasheet URL listed for LCSC part {lcsc}"
            )));
        }

        let pdf_bytes = self.download_pdf_with_fallbacks(
            &lcsc,
            &entry.datasheet_download_urls,
            entry.catalog_match.datasheet_url.as_deref(),
            &target_path,
        )?;
        write_file_atomically(out_dir, &target_path, &pdf_bytes)?;

        Ok(PartsDatasheetResult {
            lcsc,
            datasheet_path: target_path.to_string_lossy().into_owned(),
            datasheet_url: entry.catalog_match.datasheet_url,
            cached: false,
        })
    }

    fn query_with_fallback(
        &self,
        keyword: &str,
        fetch_limit: usize,
    ) -> Result<(&'static str, Vec<CatalogEntry>), PartsError> {
        match self.query_jlcpcb(keyword, fetch_limit) {
            Ok(items) => Ok(("jlcpcb", items)),
            Err(primary_err) => {
                tracing::warn!(
                    %primary_err,
                    "jlcpcb catalog query failed; falling back to jlcsearch"
                );
                match self.query_jlcsearch(keyword, fetch_limit) {
                    Ok(items) => Ok(("jlcsearch", items)),
                    Err(fallback_err) => Err(combine_provider_errors(primary_err, fallback_err)),
                }
            }
        }
    }

    fn query_jlcpcb(
        &self,
        keyword: &str,
        page_size: usize,
    ) -> Result<Vec<CatalogEntry>, PartsError> {
        let payload = json!({
            "keyword": keyword,
            "currentPage": 1,
            "pageSize": page_size,
        })
        .to_string();

        let resp = self
            .agent
            .post(&self.config.jlcpcb_api_url)
            .header("Content-Type", "application/json")
            .header("Origin", "https://jlcpcb.com")
            .header("Referer", "https://jlcpcb.com/")
            .header("User-Agent", JLCPCB_USER_AGENT)
            .send(payload.as_str())
            .map_err(|e| PartsError::Network(format!("jlcpcb request failed: {e}")))?;

        let status = resp.status().as_u16();
        if status == 429 {
            return Err(PartsError::RateLimited {
                provider: "jlcpcb",
                detail: "HTTP 429 Too Many Requests".to_owned(),
            });
        }
        if !(200..300).contains(&status) {
            return Err(PartsError::Network(format!(
                "jlcpcb returned HTTP {status}"
            )));
        }

        let body = resp
            .into_body()
            .read_to_string()
            .map_err(|e| PartsError::Network(format!("failed to read jlcpcb response: {e}")))?;

        parse_jlcpcb_response(&body)
    }

    fn query_jlcsearch(
        &self,
        keyword: &str,
        limit: usize,
    ) -> Result<Vec<CatalogEntry>, PartsError> {
        let encoded = percent_encode_query(keyword);
        let url = format!(
            "{}?q={encoded}&limit={limit}&full=true",
            self.config.jlcsearch_api_url
        );

        let resp = self
            .agent
            .get(&url)
            .header("User-Agent", JLCSEARCH_USER_AGENT)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| PartsError::Network(format!("jlcsearch request failed: {e}")))?;

        let status = resp.status().as_u16();
        if status == 429 {
            return Err(PartsError::RateLimited {
                provider: "jlcsearch",
                detail: "HTTP 429 Too Many Requests".to_owned(),
            });
        }
        if !(200..300).contains(&status) {
            return Err(PartsError::Network(format!(
                "jlcsearch returned HTTP {status}"
            )));
        }

        let body = resp
            .into_body()
            .read_to_string()
            .map_err(|e| PartsError::Network(format!("failed to read jlcsearch response: {e}")))?;

        parse_jlcsearch_response(&body)
    }

    fn download_pdf_with_fallbacks(
        &self,
        lcsc: &str,
        candidate_urls: &[String],
        canonical_url: Option<&str>,
        target_path: &Path,
    ) -> Result<Vec<u8>, PartsError> {
        let mut errors = Vec::with_capacity(candidate_urls.len());
        for url in candidate_urls {
            match self.download_pdf(lcsc, url) {
                Ok(bytes) => return Ok(bytes),
                Err(err) => errors.push(err),
            }
        }
        Err(combine_datasheet_errors(
            lcsc,
            errors,
            canonical_url,
            target_path,
        ))
    }

    fn download_pdf(&self, lcsc: &str, url: &str) -> Result<Vec<u8>, PartsError> {
        let safe_url = sanitize_url_for_error(url);
        let resp = self
            .agent
            .get(url)
            .header("User-Agent", JLCPCB_USER_AGENT)
            .header("Accept", "application/pdf,*/*")
            .call()
            .map_err(|e| {
                PartsError::Network(format!("datasheet download failed for {lcsc}: {e}"))
            })?;

        let status = resp.status().as_u16();
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if status == 429 {
            return Err(PartsError::RateLimited {
                provider: "datasheet",
                detail: format!("HTTP 429 while fetching datasheet for {lcsc}"),
            });
        }
        if status == 404 || status == 410 {
            return Err(PartsError::NotFound(format!(
                "datasheet for {lcsc} returned HTTP {status} at {safe_url}"
            )));
        }
        if !(200..300).contains(&status) {
            return Err(PartsError::Network(format!(
                "datasheet download for {lcsc} from {safe_url} returned HTTP {status}"
            )));
        }

        let bytes = resp
            .into_body()
            .with_config()
            .limit(MAX_DATASHEET_BYTES)
            .read_to_vec()
            .map_err(|e| {
                PartsError::Network(format!("failed to read datasheet body for {lcsc}: {e}"))
            })?;

        if !bytes.starts_with(PDF_MAGIC) {
            let ct_suffix = content_type
                .as_deref()
                .map_or_default(|ct| format!(" (content-type: {ct})"));
            return Err(PartsError::Network(format!(
                "datasheet response for {lcsc} from {safe_url} is not a valid PDF{ct_suffix}"
            )));
        }

        Ok(bytes)
    }
}

/// Wraps a `PartsClient` result into the uniform protocol `Response` envelope.
pub fn into_response<T, F>(result: Result<T, PartsError>, map_ok: F) -> Response
where
    F: FnOnce(T) -> ResponseData,
{
    let meta = ResponseMeta {
        mode: ExecutionMode::Headless,
        revision: 0,
        dirty: false,
    };
    match result {
        Ok(val) => Response::success(meta, map_ok(val)),
        Err(err) => Response::failure_payload(meta, err.to_payload()),
    }
}

fn combine_provider_errors(primary: PartsError, fallback: PartsError) -> PartsError {
    match (&primary, &fallback) {
        (PartsError::RateLimited { .. }, _) => primary,
        (_, PartsError::RateLimited { .. }) => fallback,
        _ => PartsError::Network(format!(
            "all catalog providers failed (jlcpcb: {primary}; jlcsearch: {fallback})"
        )),
    }
}

fn sanitize_url_for_error(url: &str) -> &str {
    if url.contains("x-oss-security-token") || url.contains("x-oss-signature") {
        url.split('?').next().unwrap_or(url)
    } else {
        url
    }
}

fn combine_datasheet_errors(
    lcsc: &str,
    errors: Vec<PartsError>,
    canonical_url: Option<&str>,
    target_path: &Path,
) -> PartsError {
    if errors
        .iter()
        .all(|err| matches!(err, PartsError::NotFound(_)))
    {
        if errors.len() == 1 {
            return errors.into_iter().next().unwrap();
        }
        let details: Vec<String> = errors
            .into_iter()
            .map(|err| match err {
                PartsError::NotFound(msg) => msg,
                other => other.to_string(),
            })
            .collect();
        return PartsError::NotFound(format!(
            "all datasheet URLs for {lcsc} returned not found ({})",
            details.join("; ")
        ));
    }

    if let Some(rl) = errors
        .iter()
        .position(|err| matches!(err, PartsError::RateLimited { .. }))
    {
        return errors.into_iter().nth(rl).unwrap();
    }

    let details: Vec<String> = errors
        .into_iter()
        .map(|err| match err {
            PartsError::Network(msg) | PartsError::NotFound(msg) => msg,
            other => other.to_string(),
        })
        .collect();
    let cache_hint = match canonical_url {
        Some(url) => format!(
            "download manually from {url} and save to {} to populate the local cache",
            target_path.display()
        ),
        None => format!(
            "download manually and save to {} to populate the local cache",
            target_path.display()
        ),
    };
    PartsError::Network(format!("{}; {cache_hint}", details.join("; ")))
}

fn collect_unique_urls<const N: usize>(candidates: [Option<String>; N]) -> Vec<String> {
    let mut urls = Vec::with_capacity(N);
    for url in candidates.into_iter().flatten() {
        if !urls.iter().any(|existing| existing == &url) {
            urls.push(url);
        }
    }
    urls
}

/// Validates and normalizes an LCSC part ID (e.g., `"c6972"` -> `"C6972"`).
pub fn normalize_lcsc_id(raw: &str) -> Result<String, PartsError> {
    let trimmed = raw.trim().to_ascii_uppercase();
    let Some(digits) = trimmed.strip_prefix('C') else {
        return Err(PartsError::Validation(format!(
            "invalid LCSC part number '{raw}': must start with 'C' followed by digits (e.g. C6972)"
        )));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(PartsError::Validation(format!(
            "invalid LCSC part number '{raw}': must be 'C' followed by ASCII digits (e.g. C6972)"
        )));
    }
    Ok(trimmed)
}

fn is_valid_pdf_file(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut header = [0u8; 5];
    file.read_exact(&mut header).is_ok() && header == PDF_MAGIC
}

fn write_file_atomically(
    out_dir: &Path,
    target_path: &Path,
    bytes: &[u8],
) -> Result<(), PartsError> {
    fs::create_dir_all(out_dir)?;
    let mut tmp = NamedTempFile::new_in(out_dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(target_path).map_err(|e| e.error)?;
    Ok(())
}

fn parse_jlcpcb_response(body: &str) -> Result<Vec<CatalogEntry>, PartsError> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|e| PartsError::Network(format!("invalid JSON from jlcpcb: {e}")))?;

    let root = parsed.as_object().ok_or_else(|| {
        PartsError::Network("unexpected jlcpcb response schema: expected JSON object".to_owned())
    })?;

    if let Some(code_val) = root.get("code") {
        let code_num = code_val
            .as_i64()
            .or_else(|| code_val.as_str().and_then(|s| s.trim().parse::<i64>().ok()));
        let msg = non_empty_str(root.get("message")).or_else(|| non_empty_str(root.get("msg")));
        match code_num {
            Some(200) => {}
            Some(429) => {
                let detail = msg.unwrap_or_else(|| "API code 429".to_owned());
                return Err(PartsError::RateLimited {
                    provider: "jlcpcb",
                    detail,
                });
            }
            Some(other) => {
                let detail = match msg {
                    Some(m) => format!("jlcpcb API error code {other}: {m}"),
                    None => format!("jlcpcb API error code {other}"),
                };
                return Err(PartsError::Network(detail));
            }
            None => {
                let detail = match msg {
                    Some(m) => format!("jlcpcb API non-numeric error code ({code_val}): {m}"),
                    None => format!("jlcpcb API non-numeric error code ({code_val})"),
                };
                return Err(PartsError::Network(detail));
            }
        }
    }

    let page_info = root
        .get("data")
        .and_then(Value::as_object)
        .and_then(|d| d.get("componentPageInfo"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            PartsError::Network(
                "unexpected jlcpcb response schema: missing data.componentPageInfo".to_owned(),
            )
        })?;

    let items = match page_info.get("list") {
        Some(Value::Array(arr)) => arr.as_slice(),
        Some(Value::Null) | None => &[],
        Some(_) => {
            return Err(PartsError::Network(
                "unexpected jlcpcb response schema: data.componentPageInfo.list is not an array"
                    .to_owned(),
            ));
        }
    };

    Ok(items
        .iter()
        .filter_map(Value::as_object)
        .filter_map(parse_jlcpcb_item)
        .collect())
}

fn parse_jlcpcb_item(item: &serde_json::Map<String, Value>) -> Option<CatalogEntry> {
    let lcsc = non_empty_str(item.get("componentCode"))?;
    let unit_price_usd = item
        .get("componentPrices")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|tier| tier.get("productPrice"))
        .and_then(value_as_f64);

    let is_basic = item
        .get("componentLibraryType")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("base"));
    let is_preferred = item
        .get("preferredComponentFlag")
        .is_some_and(value_is_truthy);
    let library_class = classify_library(is_basic, is_preferred);

    let data_manual_url = non_empty_str(item.get("dataManualUrl"));
    let oss_url = non_empty_str(item.get("dataManualFileAccessIdUrl"));
    let official_url = non_empty_str(item.get("dataManualOfficialLink"));
    let datasheet_url = data_manual_url.clone().or_else(|| official_url.clone());
    let datasheet_download_urls = collect_unique_urls([oss_url, data_manual_url, official_url]);

    let product_url = Some(format!("https://www.lcsc.com/product-detail/{lcsc}.html"));
    Some(CatalogEntry {
        catalog_match: PartCatalogMatch {
            lcsc,
            mpn: non_empty_str(item.get("componentModelEn")),
            manufacturer: non_empty_str(item.get("componentBrandEn")),
            package: non_empty_str(item.get("componentSpecificationEn")),
            library_class,
            assembly_bucket: library_class.assembly_bucket(),
            stock: item.get("stockCount").and_then(Value::as_i64).unwrap_or(0),
            unit_price_usd,
            datasheet_url,
            product_url,
            description: non_empty_str(item.get("describe")),
        },
        datasheet_download_urls,
    })
}

fn parse_jlcsearch_response(body: &str) -> Result<Vec<CatalogEntry>, PartsError> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|e| PartsError::Network(format!("invalid JSON from jlcsearch: {e}")))?;

    let items = match &parsed {
        Value::Object(map) => map
            .get("components")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice),
        Value::Array(arr) => arr.as_slice(),
        _ => &[],
    };

    Ok(items
        .iter()
        .filter_map(Value::as_object)
        .filter_map(parse_jlcsearch_item)
        .collect())
}

fn parse_jlcsearch_item(item: &serde_json::Map<String, Value>) -> Option<CatalogEntry> {
    let lcsc = format_jlcsearch_lcsc(item.get("lcsc"))?;
    let extra = parse_extra_object(item.get("extra"));

    let is_basic = item
        .get("is_basic")
        .or_else(|| item.get("basic"))
        .is_some_and(value_is_truthy);
    let is_preferred = item.get("is_preferred").is_some_and(value_is_truthy);
    let library_class = classify_library(is_basic, is_preferred);

    let manufacturer = extra
        .as_ref()
        .and_then(|e| e.get("manufacturer"))
        .and_then(|m| m.get("name"))
        .and_then(|v| non_empty_str(Some(v)));
    let package = extra
        .as_ref()
        .and_then(|e| non_empty_str(e.get("package")))
        .or_else(|| non_empty_str(item.get("package")));
    let datasheet_url = extract_jlcsearch_datasheet(item, extra.as_ref());
    let datasheet_download_urls = datasheet_url.clone().into_iter().collect();
    let product_url = Some(format!("https://www.lcsc.com/product-detail/{lcsc}.html"));

    Some(CatalogEntry {
        catalog_match: PartCatalogMatch {
            lcsc,
            mpn: non_empty_str(item.get("mfr")),
            manufacturer,
            package,
            library_class,
            assembly_bucket: library_class.assembly_bucket(),
            stock: item.get("stock").and_then(Value::as_i64).unwrap_or(0),
            unit_price_usd: item.get("price").and_then(value_as_f64),
            datasheet_url,
            product_url,
            description: non_empty_str(item.get("description")),
        },
        datasheet_download_urls,
    })
}

fn format_jlcsearch_lcsc(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::Number(n) => {
            let id = n.as_u64()?;
            if id == 0 {
                None
            } else {
                Some(format!("C{id}"))
            }
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.starts_with('C') || trimmed.starts_with('c') {
                Some(trimmed.to_ascii_uppercase())
            } else {
                Some(format!("C{trimmed}"))
            }
        }
        _ => None,
    }
}

fn parse_extra_object(val: Option<&Value>) -> Option<serde_json::Map<String, Value>> {
    match val? {
        Value::Object(map) => Some(map.clone()),
        Value::String(s) => serde_json::from_str::<Value>(s).ok().and_then(|v| match v {
            Value::Object(map) => Some(map),
            _ => None,
        }),
        _ => None,
    }
}

fn extract_jlcsearch_datasheet(
    item: &serde_json::Map<String, Value>,
    extra: Option<&serde_json::Map<String, Value>>,
) -> Option<String> {
    let from_extra = extra.and_then(|e| match e.get("datasheet")? {
        Value::Object(ds) => non_empty_str(ds.get("pdf")),
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
        _ => None,
    });
    from_extra.or_else(|| non_empty_str(item.get("datasheet")))
}

const fn classify_library(is_basic: bool, is_preferred: bool) -> PartsLibraryClass {
    if is_basic {
        PartsLibraryClass::Basic
    } else if is_preferred {
        PartsLibraryClass::PreferredExtended
    } else {
        PartsLibraryClass::Extended
    }
}

fn non_empty_str(val: Option<&Value>) -> Option<String> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn value_as_f64(val: &Value) -> Option<f64> {
    match val {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|v| v.is_finite())
}

fn value_is_truthy(val: &Value) -> bool {
    match val {
        Value::Bool(b) => *b,
        Value::Number(n) => {
            n.as_i64().is_some_and(|i| i != 0) || n.as_f64().is_some_and(|f| f != 0.0)
        }
        Value::String(s) => !s.is_empty() && !s.eq_ignore_ascii_case("false") && s != "0",
        Value::Array(arr) => !arr.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Null => false,
    }
}

fn percent_encode_query(input: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(char::from(*byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use serde_json::json;

    use super::*;

    #[test]
    fn max_datasheet_bytes_is_50_mib() {
        assert_eq!(MAX_DATASHEET_BYTES, 52_428_800);
    }

    #[test]
    fn download_pdf_maps_404_and_410_to_not_found() {
        for status_line in ["404 Not Found", "410 Gone"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut buf = [0u8; 1024];
                            let _ = stream.read(&mut buf);
                            let resp = format!(
                                "HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(resp.as_bytes());
                            return true;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
                false
            });

            let client = PartsClient::new(PartsConfig {
                jlcpcb_api_url: format!("http://{addr}/jlc"),
                jlcsearch_api_url: format!("http://{addr}/search"),
            });
            let result = client.download_pdf("C6972", &format!("http://{addr}/ds.pdf"));
            stop.store(true, Ordering::Relaxed);
            let handled_request = handle.join().unwrap();
            let err = result.unwrap_err();
            assert!(
                matches!(err, PartsError::NotFound(_)),
                "expected NotFound for {status_line}, got {err:?}"
            );
            assert!(
                handled_request,
                "expected mock server to receive a request for {status_line}"
            );
        }
    }

    #[test]
    fn combine_provider_errors_preserves_rate_limit_from_either_provider() {
        let rl_primary = PartsError::RateLimited {
            provider: "jlcpcb",
            detail: "429".into(),
        };
        let net = PartsError::Network("timeout".into());
        assert!(matches!(
            combine_provider_errors(rl_primary, net),
            PartsError::RateLimited {
                provider: "jlcpcb",
                ..
            }
        ));

        let net2 = PartsError::Network("down".into());
        let rl_fallback = PartsError::RateLimited {
            provider: "jlcsearch",
            detail: "429".into(),
        };
        assert!(matches!(
            combine_provider_errors(net2, rl_fallback),
            PartsError::RateLimited {
                provider: "jlcsearch",
                ..
            }
        ));

        assert!(matches!(
            combine_provider_errors(
                PartsError::Network("a".into()),
                PartsError::Network("b".into())
            ),
            PartsError::Network(_)
        ));
    }

    #[test]
    fn jlcsearch_helpers_cover_array_string_object_and_datasheet_variants() {
        // Top-level JSON array response
        let arr_body = r#"[{"lcsc": 6972, "mfr": "RC0603", "price": "0.0025"}]"#;
        let matches = parse_jlcsearch_response(arr_body).unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].catalog_match.lcsc, "C6972");
        assert_eq!(matches[0].catalog_match.unit_price_usd, Some(0.0025));

        // format_jlcsearch_lcsc string variants (uppercase C, lowercase c, bare digits, blank)
        assert_eq!(
            format_jlcsearch_lcsc(Some(&json!("C6972"))),
            Some("C6972".into())
        );
        assert_eq!(
            format_jlcsearch_lcsc(Some(&json!("c6972"))),
            Some("C6972".into())
        );
        assert_eq!(
            format_jlcsearch_lcsc(Some(&json!("6972"))),
            Some("C6972".into())
        );
        assert_eq!(format_jlcsearch_lcsc(Some(&json!("   "))), None);
        assert_eq!(format_jlcsearch_lcsc(Some(&json!(0))), None);

        // parse_extra_object direct JSON object arm
        let obj = json!({"package": "0603"});
        let parsed = parse_extra_object(Some(&obj)).unwrap();
        assert_eq!(parsed.get("package").and_then(Value::as_str), Some("0603"));

        // extract_jlcsearch_datasheet string arm: non-empty vs blank falling back to item
        let item_with_fallback = json!({"datasheet": "https://fallback.example/b.pdf"})
            .as_object()
            .unwrap()
            .clone();
        let extra_non_empty = json!({"datasheet": "  https://extra.example/a.pdf  "})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(
            extract_jlcsearch_datasheet(&item_with_fallback, Some(&extra_non_empty)),
            Some("https://extra.example/a.pdf".into())
        );
        let extra_blank = json!({"datasheet": "   "}).as_object().unwrap().clone();
        assert_eq!(
            extract_jlcsearch_datasheet(&item_with_fallback, Some(&extra_blank)),
            Some("https://fallback.example/b.pdf".into())
        );
    }

    #[test]
    fn value_as_f64_value_is_truthy_and_percent_encode_query_cover_all_branches() {
        // value_as_f64
        assert_eq!(value_as_f64(&json!(0.0042)), Some(0.0042));
        assert_eq!(value_as_f64(&json!(" 0.125 ")), Some(0.125));
        assert_eq!(value_as_f64(&json!("not-a-number")), None);
        assert_eq!(value_as_f64(&json!("NaN")), None);
        assert_eq!(value_as_f64(&json!("Infinity")), None);
        assert_eq!(value_as_f64(&json!("-inf")), None);
        assert_eq!(value_as_f64(&json!(true)), None);

        // value_is_truthy
        assert!(value_is_truthy(&json!(true)));
        assert!(!value_is_truthy(&json!(false)));
        assert!(!value_is_truthy(&json!(0)));
        assert!(value_is_truthy(&json!(1)));
        assert!(!value_is_truthy(&json!(0.0)));
        assert!(value_is_truthy(&json!(0.5)));
        assert!(!value_is_truthy(&json!("")));
        assert!(!value_is_truthy(&json!("false")));
        assert!(!value_is_truthy(&json!("FALSE")));
        assert!(!value_is_truthy(&json!("0")));
        assert!(value_is_truthy(&json!("1")));
        assert!(value_is_truthy(&json!("true")));
        assert!(!value_is_truthy(&json!([])));
        assert!(value_is_truthy(&json!([1])));
        assert!(!value_is_truthy(&json!({})));
        assert!(value_is_truthy(&json!({"k": 1})));
        assert!(!value_is_truthy(&json!(null)));

        // percent_encode_query
        assert_eq!(
            percent_encode_query("ESP32-S3_1.0~a b/c"),
            "ESP32-S3_1.0~a%20b%2Fc"
        );
    }

    #[test]
    fn parse_jlcpcb_item_orders_download_candidates_without_leaking_oss_url_as_canonical() {
        let item = json!({
            "componentCode": "C2878713",
            "dataManualUrl": "https://wmsc.lcsc.com/C2878713.pdf",
            "dataManualFileAccessIdUrl": "https://jlc-prod-smt.oss-eu-central-1.aliyuncs.com/C2878713.pdf?x-oss-security-token=SECRET",
            "dataManualOfficialLink": "https://www.ti.com/cn/lit/gpn/tl074a"
        });
        let entry = parse_jlcpcb_item(item.as_object().unwrap()).unwrap();
        assert_eq!(
            entry.catalog_match.datasheet_url.as_deref(),
            Some("https://wmsc.lcsc.com/C2878713.pdf")
        );
        assert_eq!(
            entry.datasheet_download_urls,
            vec![
                "https://jlc-prod-smt.oss-eu-central-1.aliyuncs.com/C2878713.pdf?x-oss-security-token=SECRET",
                "https://wmsc.lcsc.com/C2878713.pdf",
                "https://www.ti.com/cn/lit/gpn/tl074a",
            ]
        );

        // When dataManualUrl is missing, canonical falls back to dataManualOfficialLink, never OSS
        let official_only = json!({
            "componentCode": "C2878713",
            "dataManualUrl": "",
            "dataManualFileAccessIdUrl": "https://oss.example/C2878713.pdf?x-oss-signature=SIG",
            "dataManualOfficialLink": "https://www.ti.com/cn/lit/gpn/tl074a"
        });
        let entry2 = parse_jlcpcb_item(official_only.as_object().unwrap()).unwrap();
        assert_eq!(
            entry2.catalog_match.datasheet_url.as_deref(),
            Some("https://www.ti.com/cn/lit/gpn/tl074a")
        );
        assert_eq!(entry2.datasheet_download_urls.len(), 2);

        // When only OSS URL exists, canonical datasheet_url stays None while download candidate is kept
        let oss_only = json!({
            "componentCode": "C2878713",
            "dataManualFileAccessIdUrl": "https://oss.example/C2878713.pdf?x-oss-signature=SIG"
        });
        let entry3 = parse_jlcpcb_item(oss_only.as_object().unwrap()).unwrap();
        assert_eq!(entry3.catalog_match.datasheet_url, None);
        assert_eq!(
            entry3.datasheet_download_urls,
            vec!["https://oss.example/C2878713.pdf?x-oss-signature=SIG"]
        );

        // Duplicate URLs are deduplicated while preserving first-seen order
        assert_eq!(
            collect_unique_urls([
                Some("https://a.example/1.pdf".into()),
                Some("https://a.example/1.pdf".into()),
                Some("https://b.example/2.pdf".into()),
            ]),
            vec!["https://a.example/1.pdf", "https://b.example/2.pdf"]
        );
    }

    #[test]
    fn sanitize_url_for_error_redacts_presigned_oss_query_parameters() {
        assert_eq!(
            sanitize_url_for_error(
                "https://jlc-prod-smt.oss-eu-central-1.aliyuncs.com/C2878713.pdf?x-oss-security-token=TOPSECRET"
            ),
            "https://jlc-prod-smt.oss-eu-central-1.aliyuncs.com/C2878713.pdf"
        );
        assert_eq!(
            sanitize_url_for_error("https://oss.example/a.pdf?x-oss-signature=SIG123"),
            "https://oss.example/a.pdf"
        );
        assert_eq!(
            sanitize_url_for_error("https://wmsc.lcsc.com/C2878713.pdf?v=2"),
            "https://wmsc.lcsc.com/C2878713.pdf?v=2"
        );
    }

    #[test]
    fn combine_datasheet_errors_preserves_error_classes_and_adds_cache_hint() {
        let target = Path::new("datasheets/C2878713.pdf");

        // All NotFound -> NotFound
        let single_nf = combine_datasheet_errors(
            "C2878713",
            vec![PartsError::NotFound("404 at a".into())],
            Some("https://wmsc.lcsc.com/C2878713.pdf"),
            target,
        );
        assert!(matches!(single_nf, PartsError::NotFound(_)));

        let multi_nf = combine_datasheet_errors(
            "C2878713",
            vec![
                PartsError::NotFound("404 at a".into()),
                PartsError::NotFound("410 at b".into()),
            ],
            Some("https://wmsc.lcsc.com/C2878713.pdf"),
            target,
        );
        assert!(
            matches!(multi_nf, PartsError::NotFound(ref msg) if msg.contains("404 at a") && msg.contains("410 at b"))
        );

        // Any RateLimited -> RateLimited
        let rl = combine_datasheet_errors(
            "C2878713",
            vec![
                PartsError::Network("html stub".into()),
                PartsError::RateLimited {
                    provider: "datasheet",
                    detail: "429".into(),
                },
            ],
            Some("https://wmsc.lcsc.com/C2878713.pdf"),
            target,
        );
        assert!(matches!(rl, PartsError::RateLimited { .. }));

        // Network error includes canonical URL and local cache path
        let net = combine_datasheet_errors(
            "C2878713",
            vec![PartsError::Network(
                "datasheet response is not a valid PDF (content-type: text/html)".into(),
            )],
            Some("https://wmsc.lcsc.com/C2878713.pdf"),
            target,
        );
        match net {
            PartsError::Network(msg) => {
                assert!(msg.contains("content-type: text/html"));
                assert!(msg.contains("https://wmsc.lcsc.com/C2878713.pdf"));
                assert!(msg.contains("datasheets/C2878713.pdf"));
            }
            other => panic!("expected Network error, got {other:?}"),
        }

        // Network error without canonical URL still includes local cache path
        let net_no_url = combine_datasheet_errors(
            "C2878713",
            vec![PartsError::Network("invalid PDF".into())],
            None,
            target,
        );
        assert!(
            matches!(net_no_url, PartsError::Network(ref msg) if msg.contains("datasheets/C2878713.pdf"))
        );
    }

    #[test]
    fn parse_jlcpcb_response_validates_envelope_and_maps_error_codes() {
        // HTTP-200 code 429 (int and string) maps to RateLimited.
        let rl_int = parse_jlcpcb_response(r#"{"code": 429, "message": "slow down"}"#).unwrap_err();
        assert!(
            matches!(rl_int, PartsError::RateLimited { provider: "jlcpcb", ref detail } if detail == "slow down")
        );
        let rl_str = parse_jlcpcb_response(r#"{"code": " 429 ", "msg": "throttled"}"#).unwrap_err();
        assert!(
            matches!(rl_str, PartsError::RateLimited { provider: "jlcpcb", ref detail } if detail == "throttled")
        );

        // Non-200 code and non-numeric code map to Network.
        let err_500 = parse_jlcpcb_response(r#"{"code": 500, "message": "upstream"}"#).unwrap_err();
        assert!(
            matches!(err_500, PartsError::Network(ref m) if m.contains("500") && m.contains("upstream"))
        );
        let err_bad_code = parse_jlcpcb_response(r#"{"code": "ERROR"}"#).unwrap_err();
        assert!(matches!(err_bad_code, PartsError::Network(ref m) if m.contains("ERROR")));

        // Missing data.componentPageInfo maps to Network.
        let missing_info = parse_jlcpcb_response(r#"{"code": 200, "data": null}"#).unwrap_err();
        assert!(
            matches!(missing_info, PartsError::Network(ref m) if m.contains("componentPageInfo"))
        );

        // Valid zero-match responses: list null, list empty, list omitted (also string "200").
        assert!(
            parse_jlcpcb_response(
                r#"{"code": "200", "data": {"componentPageInfo": {"list": null}}}"#
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            parse_jlcpcb_response(r#"{"data": {"componentPageInfo": {}}}"#)
                .unwrap()
                .is_empty()
        );

        // Invalid list type maps to Network.
        let bad_list = parse_jlcpcb_response(
            r#"{"code": 200, "data": {"componentPageInfo": {"list": "bad"}}}"#,
        )
        .unwrap_err();
        assert!(matches!(bad_list, PartsError::Network(ref m) if m.contains("list")));
    }
}
