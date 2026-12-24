//! Automatic source selection for authenticated GitHub release assets on every Host.
use crate::GithubReleaseUtil::{
    ensureDownloadActive, updateHttpRequest, validateDownloadedUpdatePackage,
    validateUpdatePackageSource,
};
use crate::UpdateHttp::{requestOptional, UpdateHttpEvent};
use operit_host_api::{
    HostManager::HostManager, HttpDownloadControl, HttpHost,
};
use std::sync::{Arc, Mutex};

// Originally imported from Operit 1. Availability is measured per artifact.
const MIRRORS: &[&str] = &[
    "https://ghfast.top/",
    "https://ghproxy.net/",
    "https://gh-proxy.com/",
    "https://v4.gh-proxy.org/",
    "https://gh.h233.eu.org/",
    "https://ghproxy.1888866.xyz/",
    "https://github.boki.moe/",
    "https://gh.monlor.com/",
    "https://fastgit.cc/",
    "https://github.ednovas.xyz/",
    "https://ghfile.geekertao.top/",
    "https://gh.chjina.com/",
    "https://ghpxy.hwinzniej.top/",
    "https://cdn.crashmc.com/",
    "https://git.yylx.win/",
    "https://gitproxy.mrhjx.cn/",
    "https://ghproxy.cxkpro.top/",
    "https://gh.llkk.cc/",
    "https://gh.nxnow.top/",
    "https://gh.zwy.one/",
    "https://ghproxy.monkeyray.net/",
    "https://gh.dpik.top/",
    "https://gh.shiina-rimo.cafe/",
    "https://ghproxy.xzhouqd.com/",
    "https://git.820828.xyz/",
    "https://github.boringhex.top/",
    "https://gitproxy.127731.xyz/",
];
// Ping requests only the 8-byte magic header and disconnects immediately; it never
// downloads a sample body to measure throughput.
const PING_BYTES: usize = 8;
const UPDATE_PROBE_TIMEOUT_MS: u64 = 10_000;
const PING_COMPLETE: &str = "UPDATE_SOURCE_PING_COMPLETE";
/// Fixed priority for automatic updates: documented stable mirrors first, then
/// GitHub direct, then the remaining catalog in its stable order.
const PREFERRED_MIRRORS: &[&str] = &["https://gh-proxy.com/", "https://v4.gh-proxy.org/"];
/// Stop probing once enough reachable candidates are known so a few dead
/// mirrors cannot delay a healthy download.
const MAX_PINGED_SOURCES: usize = 5;

/// Lists explicit choices from the same catalog used by automatic selection.
pub fn downloadSources() -> Vec<String> {
    std::iter::once("direct".to_owned())
        .chain(MIRRORS.iter().map(|prefix| prefix.to_string()))
        .collect()
}

/// Rejects unknown source identifiers instead of accepting arbitrary proxy URLs.
pub fn validateSource(source: Option<&str>) -> Result<(), String> {
    match source {
        None | Some("direct") => Ok(()),
        Some(prefix) if MIRRORS.contains(&prefix) => Ok(()),
        Some(_) => Err("Unknown update download source".into()),
    }
}

/// Resolves one authenticated asset through an explicitly selected source.
pub fn selectedUrl(url: &str, name: &str, source: &str) -> Result<String, String> {
    validateUpdatePackageSource(url, name)?;
    validateSource(Some(source))?;
    Ok(if source == "direct" { url.into() } else { format!("{source}{url}") })
}

/// Derives candidates for a caller-validated public GitHub release asset URL.
fn sources(url: &str) -> Vec<String> {
    std::iter::once(url.to_string())
        .chain(MIRRORS.iter().map(|prefix| format!("{prefix}{url}")))
        .collect()
}

/// Fixed automatic order: documented mirrors, direct GitHub, remaining mirrors.
fn automaticSources(url: &str) -> Vec<String> {
    let mut result = Vec::new();
    for prefix in PREFERRED_MIRRORS {
        result.push(format!("{prefix}{url}"));
    }
    result.push(url.to_string());
    for candidate in sources(url) {
        if !result.contains(&candidate) {
            result.push(candidate);
        }
    }
    result
}

/// Checks one byte of sample so HTML gateways and non-archive responses never pass a ping.
fn validateSample(prefix: &[u8], name: &str) -> Result<(), String> {
    if name.ends_with(".update.json") {
        if prefix
            .iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace())
            == Some(b'{')
        {
            return Ok(());
        }
        return Err("Download source returned invalid update metadata".into());
    }
    if prefix.starts_with(b"\xfd7zXZ\0") || prefix.starts_with(b"PK\x03\x04") {
        return Ok(());
    }
    validateDownloadedUpdatePackage(prefix, name)
}

/// Pings one source for liveness and format only; speed is never ranked.
async fn probe(
    url: &str,
    http: Arc<dyn HttpHost>,
    control: HttpDownloadControl,
    expectedRangeTotal: Option<u64>,
    validate: impl Fn(&[u8]) -> Result<(), String> + Send + 'static,
) -> Result<Option<()>, String> {
    let sample = Arc::new(Mutex::new(Vec::with_capacity(PING_BYTES)));
    let sink = sample.clone();
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 4;
    request.readTimeoutSeconds = 5;
    request.headers.extend([
        (
            "Range".into(),
            format!("bytes=0-{}", PING_BYTES - 1),
        ),
        ("Accept-Encoding".into(), "identity".into()),
    ]);
    let result = requestOptional(http, request, control, move |event| {
        match event {
            UpdateHttpEvent::Head(head) => {
                if head.statusCode != 200 && head.statusCode != 206 {
                    return Err(format!("Unexpected download source status {}", head.statusCode));
                }
                if head.headers.iter().any(|(key, value)| {
                    key.eq_ignore_ascii_case("content-type")
                        && value
                            .split(';')
                            .next()
                            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/html"))
                }) {
                    return Err("Download source returned HTML".into());
                }
                if let Some(expected) = expectedRangeTotal {
                    let total = head
                        .headers
                        .iter()
                        .find(|(key, _)| key.eq_ignore_ascii_case("content-range"))
                        .and_then(|(_, value)| value.rsplit('/').next())
                        .and_then(|value| value.parse::<u64>().ok())
                        .or_else(|| {
                            head.headers
                                .iter()
                                .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .and_then(|(_, value)| value.parse::<u64>().ok())
                        });
                    if total != Some(expected) {
                        return Err("Download source asset size does not match expected size".into());
                    }
                }
            }
            UpdateHttpEvent::Bytes(bytes) => {
                let mut sample = sink.lock().map_err(|e| e.to_string())?;
                if sample.len() < PING_BYTES {
                    let take = (PING_BYTES - sample.len()).min(bytes.len());
                    sample.extend_from_slice(&bytes[..take]);
                }
                if sample.len() == PING_BYTES {
                    validate(&sample)?;
                    return Err(PING_COMPLETE.into());
                }
            }
        }
        Ok(())
    })
    .await;
    match result {
        Ok(false) => Ok(None),
        Err(error) if error == PING_COMPLETE => Ok(Some(())),
        Err(error) => Err(error),
        Ok(true) => Err("Download source closed without a complete sample".into()),
    }
}

/// Pings sources in fixed priority order and keeps reachable ones in that order.
pub(crate) async fn ranked(
    url: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    optional: bool,
) -> Result<Vec<String>, String> {
    validateUpdatePackageSource(url, name)?;
    let name = name.to_owned();
    rankSources(
        url,
        context,
        control,
        optional,
        None,
        UPDATE_PROBE_TIMEOUT_MS,
        move |prefix| validateSample(prefix, &name),
    )
    .await
}

/// Selects a reachable range-capable source for a host-pinned Termux XZ release asset.
pub async fn fastestTermuxRootfsSource(
    url: &str,
    expectedBytes: u64,
    context: &HostManager,
    control: HttpDownloadControl,
) -> Result<String, String> {
    let path = url
        .strip_prefix("https://github.com/termux/proot-distro/releases/download/")
        .ok_or("Rootfs URL must reference a Termux GitHub release asset")?;
    if expectedBytes < 64 * 1024
        || !path.ends_with(".tar.xz")
        || path.contains(['?', '#'])
    {
        return Err("Invalid Termux rootfs release asset".into());
    }
    rankSources(
        url,
        context,
        control,
        false,
        Some(expectedBytes),
        15_000,
        |prefix| {
            if prefix.starts_with(b"\xfd7zXZ\0") {
                Ok(())
            } else {
                Err("Download source did not return an XZ archive".into())
            }
        },
    )
    .await?
    .into_iter()
    .next()
    .ok_or_else(|| "No reachable rootfs download source".into())
}

/// Pings sources in fixed priority order; unreachable sources fall through to the next.
async fn rankSources(
    url: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    optional: bool,
    expectedRangeTotal: Option<u64>,
    timeoutMs: u64,
    validate: impl Fn(&[u8]) -> Result<(), String> + Clone + Send + 'static,
) -> Result<Vec<String>, String> {
    ensureDownloadActive(&control)?;
    let http = context
        .httpHost
        .as_ref()
        .ok_or("HttpHost is required for updates")?;
    let clock = context
        .hostRuntimeTaskSchedulerHost
        .as_deref()
        .ok_or("Host clock is required for updates")?;
    let fixedOrder = expectedRangeTotal.is_none();
    let candidates = if fixedOrder {
        automaticSources(url)
    } else {
        sources(url)
    };
    let mut reachable = Vec::new();
    let mut absent = false;
    let mut consecutiveFailures = 0usize;
    let mut originalError = format!("Download source ping timed out after {timeoutMs}ms");
    for source in candidates {
        ensureDownloadActive(&control)?;
        let mut deadline = clock.waitForHostRuntimeDelay(timeoutMs);
        let result = tokio::select! {
            biased;
            _ = &mut deadline => Err(format!("Download source ping timed out after {timeoutMs}ms")),
            result = probe(&source, http.clone(), control.clone(), expectedRangeTotal, validate.clone()) => result,
        };
        ensureDownloadActive(&control)?;
        match result {
            Ok(Some(())) => {
                consecutiveFailures = 0;
                reachable.push(source);
                if fixedOrder && reachable.len() >= MAX_PINGED_SOURCES {
                    break;
                }
            }
            Ok(None) if source == url => {
                absent = true;
                originalError = "HTTP 404/410: update asset is unavailable".into();
            }
            Ok(None) => {}
            Err(error) => {
                if error == "UPDATE_CANCELLED" || control.isCancelled() {
                    return Err("UPDATE_CANCELLED".into());
                }
                crate::AppLogger::AppLogger::w(
                    "ApplicationUpdate",
                    &format!("Download source ping failed: {source}: {error}"),
                );
                if source == url {
                    originalError = error;
                }
                consecutiveFailures += 1;
                if consecutiveFailures >= 10 {
                    crate::AppLogger::AppLogger::w(
                        "ApplicationUpdate",
                        "10 consecutive download source pings failed; stopping source selection for this attempt",
                    );
                    break;
                }
            }
        }
    }
    ensureDownloadActive(&control)?;
    if reachable.is_empty() && !(optional && absent) {
        return Err(format!("{originalError}; no reachable download source"));
    }
    Ok(reachable)
}
