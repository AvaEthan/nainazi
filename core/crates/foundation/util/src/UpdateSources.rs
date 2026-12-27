//! Automatic source selection for authenticated GitHub release assets on every Host.
use crate::GithubReleaseUtil::{
    ensureDownloadActive, updateHttpRequest, validateDownloadedUpdatePackage,
    validateUpdatePackageSource,
};
use crate::UpdateHttp::{requestOptional, UpdateHttpEvent};
use operit_host_api::{
    HostManager::HostManager, HostRuntimeTaskSchedulerHost, HttpDownloadControl, HttpHost,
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
/// Bounded throughput sample per candidate mirror; includes connect and header time.
const SAMPLE_BYTES: usize = 64 * 1024;
const UPDATE_PROBE_TIMEOUT_MS: u64 = 10_000;
const PING_COMPLETE: &str = "UPDATE_SOURCE_SAMPLE_COMPLETE";
/// Preferred mirrors probed first, ahead of GitHub direct and the rest of the catalog.
const PREFERRED_MIRRORS: &[&str] = &["https://v4.gh-proxy.org/", "https://gh-proxy.com/"];
/// Maximum concurrent probes in a single batch; bounds sockets on mobile hosts.
const MAX_CONCURRENT_PROBES: usize = 10;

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

/// Validates sample prefix so HTML gateways and error pages never rank.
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

/// Measures real range throughput over a bounded sample (headers + body included).
async fn probe(
    url: &str,
    http: Arc<dyn HttpHost>,
    clock: Arc<dyn HostRuntimeTaskSchedulerHost>,
    control: HttpDownloadControl,
    sampleBytes: usize,
    expectedRangeTotal: Option<u64>,
    validate: impl Fn(&[u8]) -> Result<(), String> + Send + 'static,
) -> Result<Option<u64>, String> {
    let started = clock.monotonicTimeMillis().map_err(|e| e.to_string())?;
    let state = Arc::new(Mutex::new((Vec::with_capacity(8), 0usize, sampleBytes)));
    let sink = state.clone();
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 5;
    request.readTimeoutSeconds = 6;
    request.headers.extend([
        ("Range".into(), format!("bytes=0-{}", sampleBytes.saturating_sub(1))),
        ("Accept-Encoding".into(), "identity".into()),
    ]);
    let result = requestOptional(http, request, control, move |event| {
        match event {
            UpdateHttpEvent::Head(head) => {
                if head.statusCode != 206 && head.statusCode != 200 {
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
                let total = head
                    .headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-range"))
                    .and_then(|(_, value)| value.rsplit('/').next())
                    .and_then(|value| value.parse::<u64>().ok())
                    .or_else(|| {
                        if head.statusCode == 200 {
                            head.headers
                                .iter()
                                .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                                .and_then(|(_, value)| value.parse::<u64>().ok())
                        } else {
                            None
                        }
                    });
                if let Some(expected) = expectedRangeTotal {
                    if total != Some(expected) {
                        return Err("Download source asset size does not match expected size".into());
                    }
                }
                let length = head
                    .headers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.parse::<u64>().ok())
                    .unwrap_or(sampleBytes as u64);
                if length == 0 {
                    return Err("Download source Content-Length must be positive".into());
                }
                sink.lock().map_err(|e| e.to_string())?.2 =
                    (sampleBytes as u64).min(length) as usize;
            }
            UpdateHttpEvent::Bytes(bytes) => {
                let mut sample = sink.lock().map_err(|e| e.to_string())?;
                let prefixNeed = 8usize.saturating_sub(sample.0.len());
                sample.0.extend_from_slice(&bytes[..bytes.len().min(prefixNeed)]);
                sample.1 = sample.1.saturating_add(bytes.len()).min(sample.2);
                if sample.1 >= sample.2 {
                    return Err(PING_COMPLETE.into());
                }
            }
        }
        Ok(())
    })
    .await;
    match result {
        Ok(false) => return Ok(None),
        Err(error) if error != PING_COMPLETE => return Err(error),
        _ => {}
    }
    let sample = state.lock().map_err(|e| e.to_string())?;
    // A short clean-closed body is accepted for tiny fixture assets; real assets are capped at sampleBytes.
    if sample.1 == 0 || sample.0.is_empty() {
        return Err("Empty download source sample".into());
    }
    validate(&sample.0)?;
    let elapsed = clock
        .monotonicTimeMillis()
        .map_err(|e| e.to_string())?
        .saturating_sub(started)
        .max(1);
    Ok(Some((sample.1 as u64).saturating_mul(1000) / elapsed))
}

/// Ranks reachable sources by measured throughput descending (never by fixed order alone).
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
        SAMPLE_BYTES,
        move |prefix| validateSample(prefix, &name),
    )
    .await
}

/// Selects the fastest measured source for a host-pinned Termux XZ release asset.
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
        SAMPLE_BYTES,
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

/// Probes automatic candidates concurrently in bounded batches, ranks by measured speed, and respects a shared Host deadline.
///
/// Manual source selection never calls this function: `downloadUpdatePackageFromSource` and
/// `IncrementalUpdate` resolve `Some(source)` exclusively through `selectedUrl` (1 URL only)
/// and only call `ranked` when `source` is `None` (automatic mode).
///
/// Target count: after probing the preferred mirror batch, keep up to 3 verified sources sorted by
/// measured throughput (for parallel-segment mirror distribution). Any fast probe finishing after
/// the target is reached is cancelled and closed, bounding mobile socket count and probe traffic.
async fn rankSources(
    url: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    optional: bool,
    expectedRangeTotal: Option<u64>,
    timeoutMs: u64,
    sampleBytes: usize,
    validate: impl Fn(&[u8]) -> Result<(), String> + Clone + Send + 'static,
) -> Result<Vec<String>, String> {
    use futures_util::{stream::FuturesUnordered, StreamExt};

    ensureDownloadActive(&control)?;
    let http = context
        .httpHost
        .as_ref()
        .ok_or("HttpHost is required for updates")?;
    let clock = context
        .hostRuntimeTaskSchedulerHost
        .as_deref()
        .ok_or("Host clock is required for updates")?;
    let candidates = automaticSources(url);
    let mut measured: Vec<(String, u64)> = Vec::new();
    let mut directAbsent = false;
    let mut originalError = format!("Download source speed probe timed out after {timeoutMs}ms");
    const TARGET_CANDIDATES: usize = 3;
    let targetCount = TARGET_CANDIDATES;

    for batch in candidates.chunks(MAX_CONCURRENT_PROBES) {
        ensureDownloadActive(&control)?;
        let mut deadline = clock.waitForHostRuntimeDelay(timeoutMs);
        let mut probes = FuturesUnordered::new();
        for source in batch.iter().cloned() {
            let http = http.clone();
            let control = control.clone();
            let validate = validate.clone();
            let clockArc = context
                .hostRuntimeTaskSchedulerHost
                .as_ref()
                .unwrap()
                .clone();
            probes.push(async move {
                let result = probe(
                    &source,
                    http,
                    clockArc,
                    control,
                    sampleBytes,
                    expectedRangeTotal,
                    validate,
                )
                .await;
                (source, result)
            });
        }
        loop {
            let next = tokio::select! {
                biased;
                elapsed = &mut deadline => {
                    elapsed.map_err(|e| e.to_string())?;
                    None
                }
                next = probes.next() => next,
            };
            let Some((source, result)) = next else {
                drop(probes);
                break;
            };
            ensureDownloadActive(&control)?;
            match result {
                Ok(Some(speed)) => measured.push((source, speed)),
                Ok(None) if source == url => {
                    directAbsent = true;
                    originalError = "HTTP 404/410: update asset is unavailable".into();
                }
                Ok(None) => {}
                Err(error) => {
                    if error == "UPDATE_CANCELLED" || control.isCancelled() {
                        return Err("UPDATE_CANCELLED".into());
                    }
                    crate::AppLogger::AppLogger::w(
                        "ApplicationUpdate",
                        &format!("Download source probe failed: {source}: {error}"),
                    );
                    if source == url {
                        originalError = error;
                    }
                }
            }
            if measured.len() >= targetCount {
                drop(probes);
                break;
            }
        }
        if measured.len() >= targetCount {
            break;
        }
    }

    ensureDownloadActive(&control)?;
    // Stable sort: equal speeds preserve preference order.
    measured.sort_by(|a, b| b.1.cmp(&a.1));
    let mut rankedUrls = Vec::new();
    for (source, speed) in measured {
        crate::AppLogger::AppLogger::i(
            "ApplicationUpdate",
            &format!("Download source measured {speed} B/s: {source}"),
        );
        rankedUrls.push(source);
    }
    if rankedUrls.is_empty() && !(optional && directAbsent) {
        return Err(format!("{originalError}; no reachable download source"));
    }
    Ok(rankedUrls)
}
