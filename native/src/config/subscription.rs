use super::{Catalog, Document, Draft, Kind, array, string, subscription_merge, user_agent};
use crate::storage::DOCUMENT_LIMIT;
use anyhow::{Context, Result, ensure};
use base64::{
    Engine, alphabet,
    engine::{
        DecodePaddingMode,
        general_purpose::{GeneralPurpose, GeneralPurposeConfig},
    },
};
use futures_util::{StreamExt, future::join_all};
use reqwest::{
    Client, RequestBuilder, Response,
    header::{AUTHORIZATION, HeaderMap, USER_AGENT},
};
use serde_json::{Value, json};
use std::{io::Read, time::Duration};
use url::Url;

const LENIENT_B64_CFG: GeneralPurposeConfig = GeneralPurposeConfig::new()
    .with_decode_padding_mode(DecodePaddingMode::Indifferent)
    .with_decode_allow_trailing_bits(true);
const LENIENT_STANDARD: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, LENIENT_B64_CFG);
const LENIENT_URL_SAFE: GeneralPurpose = GeneralPurpose::new(&alphabet::URL_SAFE, LENIENT_B64_CFG);

/// Retain the encrypted document in the catalogue. Only the compiled
/// runtime configuration should contain decrypted values.
pub fn profile(text: &str, item: &Value) -> Result<Value> {
    let input = text.trim_start_matches('\u{feff}').trim_start();
    if !input.starts_with("-----BEGIN AGE ENCRYPTED FILE-----") {
        return super::parse(input);
    }
    let keys = string(item, "ageSecretKey")
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|v| v.starts_with("AGE-SECRET-KEY-1") || v.starts_with("AGE-SECRET-KEY-PQ-1"))
        .take(16)
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(!keys.is_empty(), "此订阅已使用 age 加密，请填写解密私钥");
    let ids = age::IdentityFile::from_buffer(keys.as_bytes())
        .map_err(|_| anyhow::anyhow!("age 私钥格式有误"))?
        .into_identities()
        .map_err(|_| anyhow::anyhow!("无法读取 age 私钥"))?;
    let decryptor = age::Decryptor::new_buffered(age::armor::ArmoredReader::new(input.as_bytes()))
        .map_err(|_| anyhow::anyhow!("age 加密数据格式有误"))?;
    let mut reader = decryptor
        .decrypt(ids.iter().map(|id| id.as_ref() as &dyn age::Identity))
        .map_err(|_| anyhow::anyhow!("age 解密失败，请核对私钥"))?
        .take(DOCUMENT_LIMIT + 1);
    let mut plain = String::new();
    reader
        .read_to_string(&mut plain)
        .map_err(|_| anyhow::anyhow!("age 数据解密失败"))?;
    ensure!(plain.len() as u64 <= DOCUMENT_LIMIT, "解密后的订阅文件过大");
    super::parse(&plain)
}

pub fn parse_url(s: &str) -> Result<Url> {
    let url = Url::parse(s.trim()).context("请输入完整的 HTTP 或 HTTPS 地址")?;
    ensure!(
        matches!(url.scheme(), "https" | "http") && url.host().is_some(),
        "仅支持 HTTP 和 HTTPS 订阅"
    );
    Ok(url)
}

/// Some subscription servers send a gzip or zlib body without setting
/// Content-Encoding. Match FlClash's `decompressUnlabeled` bounded to `limit`.
fn decompress_unlabeled(bytes: Vec<u8>, limit: u64) -> Result<Vec<u8>> {
    let decoded = match bytes.as_slice() {
        [0x1f, 0x8b, ..] => {
            let mut out = Vec::new();
            let res = flate2::read::GzDecoder::new(bytes.as_slice())
                .take(limit + 1)
                .read_to_end(&mut out);
            match res {
                Ok(_) => Some(out),
                Err(_) => None,
            }
        }
        [0x78, flags, ..] if ((0x78u16 << 8) | (*flags as u16)).is_multiple_of(31) => {
            let mut out = Vec::new();
            let res = flate2::read::ZlibDecoder::new(bytes.as_slice())
                .take(limit + 1)
                .read_to_end(&mut out);
            match res {
                Ok(_) => Some(out),
                Err(_) => None,
            }
        }
        _ => None,
    };
    if let Some(out) = decoded {
        ensure!(out.len() as u64 <= limit, "解压后的订阅文件过大");
        Ok(out)
    } else {
        Ok(bytes)
    }
}

pub async fn read_body(response: Response, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "服务器返回 HTTP {}",
        response.status().as_u16()
    );
    let mut stream = response.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| e.without_url())?;
        ensure!((out.len() + chunk.len()) as u64 <= limit, "下载文件过大");
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub struct UaResponse {
    pub label: String,
    pub text: String,
}

pub struct Download {
    pub item: Value,
    pub text: String,
    pub multi_responses: Vec<UaResponse>,
    pub failed_agents: Vec<String>,
}

enum FetchError {
    UaRejected(anyhow::Error),
    Fatal(anyhow::Error),
}

impl FetchError {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::UaRejected(e) | Self::Fatal(e) => e,
        }
    }
}

async fn fetch_text_detailed(
    request: RequestBuilder,
) -> std::result::Result<(HeaderMap, String), FetchError> {
    let response = request.send().await.map_err(|e| {
        FetchError::Fatal(anyhow::Error::new(e.without_url()).context("订阅下载失败"))
    })?;
    let status = response.status();
    if !status.is_success() {
        let err = anyhow::anyhow!("服务器返回 HTTP {}", status.as_u16());
        return Err(if matches!(status.as_u16(), 400 | 403 | 406 | 415 | 422) {
            FetchError::UaRejected(err)
        } else {
            FetchError::Fatal(err)
        });
    }
    let headers = response.headers().clone();
    let raw = read_body(response, DOCUMENT_LIMIT)
        .await
        .map_err(FetchError::Fatal)?;
    let body = decompress_unlabeled(raw, DOCUMENT_LIMIT).map_err(FetchError::Fatal)?;
    let text = String::from_utf8(body)
        .context("订阅不是 UTF-8 文本")
        .map_err(FetchError::Fatal)?;
    Ok((headers, text))
}

async fn fetch_text(request: RequestBuilder) -> Result<(HeaderMap, String)> {
    fetch_text_detailed(request)
        .await
        .map_err(FetchError::into_error)
}

/// Recognize only lists of standalone links. An embedded URL in YAML, a
/// provider's error page or a redirect must never replace a valid profile.
/// Note: Valid share links (e.g. `anytls://...#剩余流量: 100GB`) may carry `: `
/// or trailing `:` inside their fragment/query after `scheme://`.
pub(crate) fn link_text(text: &str) -> Option<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    let text = text.trim_start_matches('\u{feff}');
    let lines = if text.contains("://") {
        Cow::Borrowed(text)
    } else {
        if text.contains(':') || text.trim_start().starts_with("-----BEGIN AGE") {
            return None;
        }
        let compact = text.split_ascii_whitespace().collect::<String>();
        if compact.is_empty() {
            return None;
        }
        let raw = [&LENIENT_STANDARD, &LENIENT_URL_SAFE]
            .iter()
            .find_map(|codec| codec.decode(&compact).ok())?;
        let decoded = String::from_utf8(raw).ok()?;
        if !decoded.contains("://") {
            return None;
        }
        Cow::Owned(decoded)
    };
    let mut found = 0;
    let mut standalone = false;
    for line in lines
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if line.starts_with(['<', '{', '[']) {
            return None;
        }
        if let Some((scheme, body)) = line.split_once("://") {
            if !scheme.is_empty()
                && scheme
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
            {
                let scheme = scheme.to_ascii_lowercase();
                if matches!(scheme.as_str(), "http" | "https") {
                    // Subscription webpages and source URLs are not HTTP proxies.
                    standalone |= body.contains('#') || body.contains('@');
                    let authority = body.split(['/', '?', '#']).next()?;
                    if !authority
                        .rsplit_once(':')
                        .is_some_and(|(_, port)| port.parse::<u16>().is_ok_and(|n| n != 0))
                        || body
                            .strip_prefix(authority)
                            .is_some_and(|tail| tail.starts_with('/') && tail != "/")
                    {
                        return None;
                    }
                } else {
                    standalone = true;
                }
                found += 1;
                continue;
            }
            // Contains `://` but does not start with a valid scheme (e.g. `url: https://...`).
            return None;
        }
        if line.contains(": ") || line.ends_with(':') {
            return None;
        }
    }
    (standalone || found > 1).then_some(lines)
}

/// Classify a fetched profile payload's quality for auto-UA fallback:
/// - 4: Full Clash YAML profile (with proxy-groups or rules, or age-encrypted)
/// - 3: Valid Clash YAML (e.g. proxies-only YAML)
/// - 2: Valid share-link list or convertible sing-box JSON / bare proxy array
/// - 1: Unusable / non-Clash payload (e.g. HTML error page or empty/unknown JSON)
fn profile_response_tier(text: &str, item: &Value) -> u8 {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.is_empty() {
        return 1;
    }
    if trimmed.starts_with("-----BEGIN AGE ENCRYPTED FILE-----") {
        // Keep age-encrypted payloads intact so missing-key diagnostics stay accurate.
        return 4;
    }
    if link_text(text).is_some() {
        return 2;
    }
    if let Ok(val) = profile(text, item)
        && super::validate_profile(&val).is_ok()
    {
        let has_structure = !array(&val, "proxy-groups").is_empty()
            || !array(&val, "rules").is_empty()
            || val
                .get("proxy-providers")
                .is_some_and(|v| v.as_object().is_some_and(|m| !m.is_empty()));
        return if has_structure { 4 } else { 3 };
    }
    if subscription_merge::is_singbox_json(text)
        || subscription_merge::bare_proxy_list_to_profile(text).is_some()
    {
        return 2;
    }
    1
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|s| s.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn merge_headers(primary: &HeaderMap, fallback: &HeaderMap) -> HeaderMap {
    let mut out = primary.clone();
    for name in [
        "subscription-userinfo",
        "profile-web-page-url",
        "profile-update-interval",
    ] {
        if !out.contains_key(name)
            && let Some(val) = fallback.get(name)
        {
            out.insert(name, val.clone());
        }
    }
    out
}

fn read_metadata(item: &mut Value, headers: &HeaderMap) {
    if let Some(raw) = header(headers, "subscription-userinfo") {
        let mut extra = json!({});
        for field in raw.split(';') {
            if let Some((k, v)) = field.trim().split_once('=')
                && matches!(k, "upload" | "download" | "total" | "expire")
                && let Ok(v) = v.trim().parse::<u64>()
            {
                extra[k] = json!(v)
            }
        }
        item["extra"] = extra;
    }
    if let Some(s) = header(headers, "profile-web-page-url").filter(|s| parse_url(s).is_ok()) {
        item["home"] = json!(s)
    }
    if item["allowFixedInterval"] != true
        && let Some(hours) = header(headers, "profile-update-interval")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n > 0.)
    {
        item["interval"] = json!((hours * 60.).ceil().clamp(1., 35791.) as u64);
    }
}

pub fn schedule(item: &Value) -> Option<i64> {
    if item["type"] != "remote" || item["autoUpdate"] != true || item["pluginId"].is_string() {
        return None;
    }
    let mins = item["interval"]
        .as_i64()
        .or_else(|| item["interval"].as_str()?.parse().ok())?;
    if mins <= 0 {
        return None;
    }
    Some(
        item["updated"]
            .as_i64()
            .unwrap_or_default()
            .saturating_add(mins.min(35791) * 60_000),
    )
}

impl Download {
    pub async fn fetch(c: &Catalog, kind: Kind, mut item: Value) -> Result<Self> {
        let url = parse_url(string(&item, "url"))?;
        let ms = item["updateTimeout"]
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| n.min(300) * 1000)
            .or_else(|| c.app["subscriptionTimeout"].as_u64())
            .unwrap_or(30000);
        let timeout = Duration::from_millis(ms.clamp(1000, 300_000));
        let mut builder = Client::builder()
            .no_proxy()
            .timeout(timeout)
            .redirect(reqwest::redirect::Policy::limited(5));
        if item["useProxy"] == true {
            let port = c.control["mixed-port"]
                .as_u64()
                .filter(|p| *p > 0)
                .context("请先启用混合端口")?;
            builder = builder.proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{port}"))?);
        }
        let client = builder.build()?;
        let build_request = |agent: &str| {
            let mut request = client.get(url.clone()).header(USER_AGENT, agent);
            if let Some(token) = item["authToken"].as_str().filter(|s| !s.is_empty()) {
                request = request.header(AUTHORIZATION, token);
            }
            request
        };

        // Multi-UA concurrent fetch mode for remote profiles.
        let multi_targets = if kind == Kind::Profile {
            user_agent::multi_agents(c, &item)
        } else {
            Vec::new()
        };
        if !multi_targets.is_empty() {
            let futures = multi_targets.into_iter().map(|(label, ua)| {
                let req = build_request(&ua);
                async move { (label, fetch_text(req).await) }
            });
            let results = join_all(futures).await;
            let mut merged_headers = HeaderMap::new();
            let mut multi_responses = Vec::new();
            let mut failed_agents = Vec::new();
            let mut first_err = None;
            for (label, res) in results {
                match res {
                    Ok((headers, text)) => {
                        merged_headers = merge_headers(&merged_headers, &headers);
                        multi_responses.push(UaResponse { label, text });
                    }
                    Err(err) => {
                        failed_agents.push(label);
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
            if multi_responses.is_empty() {
                return Err(first_err.unwrap_or_else(|| anyhow::anyhow!("订阅下载失败")));
            }
            read_metadata(&mut item, &merged_headers);
            if string(&item, "name").trim().is_empty() {
                item["name"] = json!(url.host_str().unwrap_or("订阅"));
            }
            item["type"] = json!("remote");
            let text = multi_responses[0].text.clone();
            return Ok(Self {
                item,
                text,
                multi_responses,
                failed_agents,
            });
        }

        // Single-UA mode (default: FlClash v0.9.7 with smart fallback chain in auto mode).
        let custom_agent = user_agent::effective(c, &item);
        let default_ua = user_agent::default_agent();
        let primary_ua = custom_agent.as_deref().unwrap_or(&default_ua);
        let started = tokio::time::Instant::now();

        let (headers, text) = if kind == Kind::Profile && custom_agent.is_none() {
            let mut best: Option<(u8, HeaderMap, String)> = None;
            let mut first_err: Option<anyhow::Error> = None;

            match fetch_text_detailed(build_request(primary_ua)).await {
                Ok((h, t)) => {
                    let tier = profile_response_tier(&t, &item);
                    best = Some((tier, h, t));
                }
                Err(FetchError::UaRejected(err)) => first_err = Some(err),
                Err(FetchError::Fatal(err)) => return Err(err),
            }

            // In auto mode, if FlClash did not return a full Clash YAML profile (tier < 4),
            // fall back through Clash Party (clash.meta) and Mihomo within the timeout budget.
            // MESL hosts enforce a client UA whitelist at Cloudflare edge, so include MESL's
            // client UA when probing a MESL subscription URL directly.
            if best.as_ref().is_none_or(|(tier, _, _)| *tier < 4) {
                let mut fallbacks: Vec<String> =
                    user_agent::fallback_agents().into_iter().collect();
                if crate::engine::plugins::mesl::matches_url(url.as_str()) {
                    fallbacks.insert(0, crate::engine::plugins::mesl::USER_AGENT.to_owned());
                }
                for fallback in fallbacks {
                    let remaining = timeout.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        break;
                    }
                    let Ok((cand_headers, cand_text)) =
                        fetch_text(build_request(&fallback).timeout(remaining)).await
                    else {
                        continue;
                    };
                    let cand_tier = profile_response_tier(&cand_text, &item);
                    match &best {
                        Some((best_tier, best_headers, _)) if cand_tier > *best_tier => {
                            let merged_h = merge_headers(&cand_headers, best_headers);
                            best = Some((cand_tier, merged_h, cand_text));
                        }
                        None => {
                            best = Some((cand_tier, cand_headers, cand_text));
                        }
                        _ => {}
                    }
                    if best.as_ref().is_some_and(|(tier, _, _)| *tier >= 4) {
                        break;
                    }
                }
            }

            match best {
                Some((_, h, t)) => (h, t),
                None => return Err(first_err.unwrap_or_else(|| anyhow::anyhow!("订阅下载失败"))),
            }
        } else {
            fetch_text(build_request(primary_ua)).await?
        };

        read_metadata(&mut item, &headers);
        if string(&item, "name").trim().is_empty() {
            item["name"] = json!(url.host_str().unwrap_or("订阅"))
        }
        item["type"] = json!("remote");
        Ok(Self {
            item,
            text,
            multi_responses: Vec::new(),
            failed_agents: Vec::new(),
        })
    }

    pub fn apply(self, draft: &mut Draft, kind: Kind) -> Result<String> {
        if let Some(id) = self.item["id"].as_str().map(str::to_owned) {
            *draft.catalog.item_mut(kind, &id)? = self.item;
            let doc = match kind {
                Kind::Profile => Document::Profile(id.clone()),
                Kind::Override => Document::Override(id.clone()),
            };
            draft.edit(&doc, self.text)?;
            Ok(id)
        } else {
            draft.add(kind, self.item, self.text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

    #[test]
    fn link_detection_keeps_profiles_and_error_pages_out_and_accepts_anytls_fragments() {
        let raw = "trojan://test@127.0.0.1:443#A\ninvalid\nsocks5://127.0.0.1:1234";
        for encoded in [
            raw.to_string(),
            STANDARD.encode(raw),
            URL_SAFE_NO_PAD.encode(raw),
        ] {
            assert_eq!(link_text(&encoded).as_deref(), Some(raw));
        }
        // AnyTLS links with `: ` and trailing `:` inside #fragment must be accepted!
        let anytls_raw = "anytls://pw@hk.example:443?sni=hk.example#剩余流量: 100 GB\nanytls://pw@jp.example:8443#日本:";
        for encoded in [anytls_raw.to_string(), STANDARD.encode(anytls_raw)] {
            assert_eq!(link_text(&encoded).as_deref(), Some(anytls_raw));
        }
        for bad in [
            "proxies: []\nurl: https://example.invalid",
            "bad",
            "<html>\ntrojan://a@127.0.0.1:443",
            "https://example.invalid",
            "https://example.invalid:1234/error",
            "https://example.invalid:1234",
            "-----BEGIN AGE ENCRYPTED FILE-----",
        ] {
            assert!(link_text(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn unlabeled_gzip_decompresses_cleanly() -> Result<()> {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write;
        let payload = b"proxies: []\nrules: ['MATCH,DIRECT']\n";
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(payload)?;
        let gz = enc.finish()?;
        assert_eq!(decompress_unlabeled(gz, DOCUMENT_LIMIT)?, payload);
        assert_eq!(
            decompress_unlabeled(payload.to_vec(), DOCUMENT_LIMIT)?,
            payload
        );
        Ok(())
    }

    #[tokio::test]
    async fn retry_retains_first_valid_links_and_headers() -> Result<()> {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let dir = tempfile::tempdir()?;
        let ws = crate::storage::Workspace::open(dir.path().into())?;
        let c = Catalog::load(&ws)?;
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/feed", server.local_addr()?);
        let links = STANDARD.encode("socks5://127.0.0.1:9999#A");
        let first = links.clone();
        let task = tokio::spawn(async move {
            for (ua, body, quota) in [
                ("FlClash/v0.9.7", first.as_str(), 123),
                ("mihomo.party", "<html>error</html>", 9),
                ("Mihomo", "<html>error</html>", 8),
            ] {
                let (mut socket, _) = server.accept().await?;
                let mut buf = [0; 2048];
                let n = socket.read(&mut buf).await?;
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.contains(ua), "expected {ua} in {req}");
                socket.write_all(format!("HTTP/1.1 200 OK\r\nSubscription-Userinfo: total={quota}\r\nConnection: close\r\n\r\n{body}").as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let d = Download::fetch(&c, Kind::Profile, json!({"url":url})).await?;
        assert_eq!(d.text, links);
        assert_eq!(d.item["extra"]["total"], 123);
        task.await??;
        Ok(())
    }

    #[tokio::test]
    async fn auto_fallback_rescues_non_clash_primary_with_clash_party_profile() -> Result<()> {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let dir = tempfile::tempdir()?;
        let ws = crate::storage::Workspace::open(dir.path().into())?;
        let c = Catalog::load(&ws)?;
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/sub", server.local_addr()?);
        let task = tokio::spawn(async move {
            for (ua, body) in [
                ("FlClash/v0.9.7", "<html>unsupported</html>"),
                (
                    "mihomo.party",
                    "proxies:\n  - {name: HK, type: anytls, server: hk.example, port: 443, password: p}\nrules: ['MATCH,DIRECT']\n",
                ),
            ] {
                let (mut socket, _) = server.accept().await?;
                let mut buf = [0; 2048];
                let n = socket.read(&mut buf).await?;
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(req.contains(ua), "expected {ua} in {req}");
                socket
                    .write_all(
                        format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{body}").as_bytes(),
                    )
                    .await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let d = Download::fetch(&c, Kind::Profile, json!({"url":url})).await?;
        assert!(d.text.contains("type: anytls"));
        task.await??;
        Ok(())
    }

    #[tokio::test]
    async fn multi_ua_fetches_concurrently_and_tolerates_partial_failure() -> Result<()> {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let dir = tempfile::tempdir()?;
        let ws = crate::storage::Workspace::open(dir.path().into())?;
        let c = Catalog::load(&ws)?;
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/multi", server.local_addr()?);
        let task = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut socket, _) = server.accept().await?;
                let mut buf = [0; 2048];
                let n = socket.read(&mut buf).await?;
                let req = String::from_utf8_lossy(&buf[..n]);
                let resp = if req.contains("FlClash/v0.9.7") {
                    "HTTP/1.1 200 OK\r\nSubscription-Userinfo: total=500\r\nConnection: close\r\n\r\nproxies:\n  - {name: HK, type: anytls, server: hk.example, port: 8443, password: p}\nrules: ['MATCH,DIRECT']\n"
                } else if req.contains("mihomo.party") {
                    "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nproxies:\n  - {name: HK, type: trojan, server: hk.example, port: 443, password: p}\nrules: ['MATCH,DIRECT']\n"
                } else {
                    "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n\r\nerr"
                };
                socket.write_all(resp.as_bytes()).await?;
            }
            Ok::<_, std::io::Error>(())
        });
        let d = Download::fetch(
            &c,
            Kind::Profile,
            json!({"url":url,"multiUserAgents":["flclash","clash-party","v2rayn"]}),
        )
        .await?;
        assert_eq!(d.multi_responses.len(), 2);
        assert_eq!(d.failed_agents, vec!["v2rayN".to_owned()]);
        assert_eq!(d.item["extra"]["total"], 500);
        task.await??;
        Ok(())
    }

    #[test]
    fn encrypted_yaml_roundtrip() -> Result<()> {
        use age::secrecy::ExposeSecret;
        let sk = age::pq::Identity::generate();
        let ciphertext =
            age::encrypt_and_armor(&sk.to_public(), b"rules: ['MATCH,DIRECT']").unwrap();
        assert!(profile(&ciphertext, &json!({})).is_err());
        let item = json!({"ageSecretKey":sk.to_string().expose_secret()});
        assert_eq!(profile(&ciphertext, &item)?["rules"][0], "MATCH,DIRECT");
        Ok(())
    }

    #[test]
    fn interval_and_quota() {
        let mut h = HeaderMap::new();
        h.insert(
            "subscription-userinfo",
            "upload=11; download=22; total=99; expire=0"
                .parse()
                .unwrap(),
        );
        h.insert("profile-update-interval", "1.5".parse().unwrap());
        let mut item = json!({"type":"remote","updated":1000});
        read_metadata(&mut item, &h);
        assert_eq!(item["extra"]["download"], 22);
        assert_eq!(schedule(&item), None);
        item["autoUpdate"] = json!(true);
        assert_eq!(schedule(&item), Some(5_401_000));
        assert!(parse_url("file:///tmp/test").is_err());
    }

    #[tokio::test]
    async fn remote_import_and_redacted_failures() -> Result<()> {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let dir = tempfile::tempdir()?;
        let ws = crate::storage::Workspace::open(dir.path().into())?;
        let mut draft = Catalog::load(&ws)?.draft();
        let server = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/example?token=private", server.local_addr()?);
        let task = tokio::spawn(async move {
            let (mut client, _) = server.accept().await.unwrap();
            let mut buf = [0; 2048];
            client.readable().await.unwrap();
            let len = client.read(&mut buf).await.unwrap();
            assert!(String::from_utf8_lossy(&buf[..len]).contains("FlClash/v0.9.7"));
            client.write_all(b"HTTP/1.1 200 OK\r\nProfile-Update-Interval: 6\r\nConnection: close\r\n\r\nproxies: []\nrules: ['MATCH,DIRECT']\n").await.unwrap();
        });
        let item = json!({"url":url,"name":"local test"});
        let d = Download::fetch(&draft.catalog, Kind::Profile, item.clone()).await?;
        assert_eq!(d.item["interval"], 360);
        d.apply(&mut draft, Kind::Profile)?;
        task.await?;
        let err = Download::fetch(&draft.catalog, Kind::Profile, item)
            .await
            .err()
            .unwrap();
        assert!(!format!("{err:#}").contains("private"));
        Ok(())
    }
}
