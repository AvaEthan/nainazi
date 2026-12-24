use super::*;
use crate::UpdateHttp::tests::Callbacks;

enum Reply {
    Bytes(Vec<u8>),
    Interrupted,
}

/// Explicit transport selection bypasses probes and never contacts another source on failure.
#[tokio::test]
async fn manual_source_is_exclusive_even_when_another_source_is_faster() {
    for (selected, interrupted) in [("direct", false), ("https://ghfast.top/", false), ("https://ghfast.top/", true)] {
        let fixture = Fixture::new();
        let original = packageUrl();
        let mirror = format!("https://ghfast.top/{original}");
        let host = Arc::new(SourcesHost {
            sources: BTreeMap::from([
                (original.clone(), source(1, Reply::Bytes(MSI.to_vec()))),
                (mirror.clone(), source(100, if interrupted { Reply::Interrupted } else { Reply::Bytes(MSI.to_vec()) })),
            ]),
            ..Default::default()
        });
        let context = fixture.context.clone().withHttpHost(host.clone())
            .withHostRuntimeTaskSchedulerHost(host.clock.clone());
        let output = format!("{RUNTIME_APPLICATION_UPDATES_DIR_PATH}/manual-test/{NAME}");
        let hash = format!("{:x}", Sha256::digest(MSI));
        let result = downloadUpdatePackageFromSource(
            &original, &output, NAME, &context, HttpDownloadControl::new(), Some(&hash),
            Some(selected), |_| {},
        ).await;
        assert_eq!(result.is_err(), interrupted);
        assert_eq!(*host.downloads.lock().unwrap(), [if selected == "direct" { original } else { mirror }]);
        assert_eq!(host.opened.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.storage.pending.load(Ordering::SeqCst), 0);
    }
}

/// Only catalog identifiers can form browser or in-app package URLs.
#[test]
fn manual_sources_reject_unknown_proxies_and_non_release_assets() {
    let url = packageUrl();
    assert!(crate::UpdateSources::selectedUrl(&url, NAME, "https://unknown.example/").is_err());
    assert!(crate::UpdateSources::selectedUrl("https://example.com/package.msi", NAME, "direct").is_err());
    assert_eq!(crate::UpdateSources::selectedUrl(&url, NAME, "direct").unwrap(), url);
}

struct Source {
    sample: Option<Vec<u8>>,
    delay: usize,
    reply: Reply,
}

#[derive(Default)]
struct SourcesHost {
    sources: BTreeMap<String, Source>,
    clock: Arc<Clock>,
    downloads: Mutex<Vec<String>>,
    pending: Mutex<BTreeMap<String, Callbacks>>,
    opened: AtomicUsize,
    closed: AtomicUsize,
}

impl HttpStreamHost for SourcesHost {
    /// Rejects transports without response metadata.
    fn openHttpByteStream(
        &self,
        _: String,
        _: HttpRequestData,
        _: HttpStreamOpenedCallback,
        _: HttpStreamChunkCallback,
        _: HttpStreamClosedCallback,
    ) -> HostResult<()> {
        panic!("response metadata required")
    }

    /// Separates speed samples from actual downloads and can leave probes pending for cancellation tests.
    fn openHttpResponseStream(
        &self,
        id: String,
        request: HttpRequestData,
        onHead: HttpStreamResponseCallback,
        onBytes: HttpStreamChunkCallback,
        onClosed: HttpStreamClosedCallback,
    ) -> HostResult<()> {
        self.opened.fetch_add(1, Ordering::SeqCst);
        let probing = request.headers.iter().any(|(name, _)| name == "Range");
        if !probing {
            self.downloads.lock().unwrap().push(request.url.clone());
        }
        let source = self
            .sources
            .get(&request.url)
            .ok_or_else(|| HostError::new("unreachable fixture source"))?;
        if probing {
            assert!(request
                .headers
                .iter()
                .any(|(name, value)| name == "Accept-Encoding" && value == "identity"));
            let Some(sample) = &source.sample else {
                self.pending.lock().unwrap().insert(
                    id,
                    Callbacks {
                        head: onHead,
                        bytes: onBytes,
                        closed: onClosed,
                    },
                );
                return Ok(());
            };
            self.clock.0.fetch_add(source.delay, Ordering::SeqCst);
            onHead(head(sample.len()));
            onBytes(sample[..sample.len().min(8)].to_vec());
            onClosed(Ok(()));
        } else {
            match &source.reply {
                Reply::Bytes(body) => {
                    onHead(head(body.len()));
                    onBytes(body.clone());
                    onClosed(Ok(()));
                }
                Reply::Interrupted => {
                    onHead(head(MSI.len()));
                    onBytes(MSI[..8].to_vec());
                    onClosed(Err("connection interrupted".into()));
                }
            }
        }
        Ok(())
    }

    /// Tracks closure of every completed, timed-out, rejected, or cancelled source.
    fn closeHttpByteStream(&self, id: &str) -> HostResult<()> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        self.pending.lock().unwrap().remove(id);
        Ok(())
    }
}

#[operit_host_api::async_trait]
impl HttpHost for SourcesHost {
    /// Keeps test data in memory.
    fn imageDelivery(&self) -> HttpImageDelivery {
        HttpImageDelivery::Bytes
    }
    /// Rejects synchronous network requests.
    async fn executeHttpRequest(&self, _: HttpRequestData) -> HostResult<HttpResponseData> {
        panic!("async only")
    }
    /// Rejects downloads outside transactional runtime storage.
    fn downloadFiles(
        &self,
        _: HttpDownloadRequest,
        _: HttpDownloadControl,
        _: HttpDownloadProgressCallback,
    ) -> HostResult<HttpDownloadResult> {
        panic!("streaming only")
    }
}

/// Creates a reachable source with a controlled sample latency and independent transfer result.
fn source(delay: usize, reply: Reply) -> Source {
    Source {
        sample: Some(MSI.to_vec()),
        delay,
        reply,
    }
}

/// Automatic selection prefers documented mirrors first, falls back past unreachable ones,
/// and never reorders reachable sources by measured speed.
#[tokio::test]
async fn fixed_priority_picks_first_reachable_source_and_falls_back_on_failure() {
    let fixture = Fixture::new();
    let original = packageUrl();
    let preferred1 = format!("https://gh-proxy.com/{original}");
    let preferred2 = format!("https://v4.gh-proxy.org/{original}");
    let ghfast = format!("https://ghfast.top/{original}");
    let mirror1 = format!("https://ghproxy.net/{original}");
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([
            // preferred1 ping fails fast (HTML gateway) -> must fall back to preferred2
            (
                preferred1.clone(),
                Source {
                    sample: Some(b"<html>gateway</html>".to_vec()),
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
            (preferred2.clone(), source(5_000, Reply::Bytes(MSI.to_vec()))),
            (ghfast.clone(), source(1, Reply::Bytes(MSI.to_vec()))),
            (mirror1.clone(), source(1, Reply::Bytes(MSI.to_vec()))),
            (original.clone(), source(1, Reply::Bytes(MSI.to_vec()))),
        ]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let output = format!("{RUNTIME_APPLICATION_UPDATES_DIR_PATH}/source-test/{NAME}");
    let hash = format!("{:x}", Sha256::digest(MSI));
    downloadUpdatePackage(
        &original,
        &output,
        NAME,
        &context,
        HttpDownloadControl::new(),
        Some(&hash),
        |_| {},
    )
    .await
    .unwrap();
    // Preferred2 ping succeeds (even with a 5s simulated ping delay vs ghfast 1ms)
    // and must be chosen without speed ranking.
    assert_eq!(
        *host.downloads.lock().unwrap(),
        vec![preferred2]
    );
    assert_eq!(fixture.storage.readBytes(&output).unwrap(), MSI);
    assert_eq!(fixture.storage.discarded.load(Ordering::SeqCst), 0);
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
}

/// Corrupt or interrupted downloads on a reachable preferred source advance to the next reachable source.
#[tokio::test]
async fn retries_in_fixed_order_and_discards_failed_files_before_switching() {
    let fixture = Fixture::new();
    let original = packageUrl();
    let preferred1 = format!("https://gh-proxy.com/{original}");
    let preferred2 = format!("https://v4.gh-proxy.org/{original}");
    let direct = original.clone();
    let html = format!("https://ghfast.top/{original}");
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([
            (preferred1.clone(), source(10, Reply::Interrupted)),
            (
                preferred2.clone(),
                source(1, Reply::Bytes([MSI, b"corrupt"].concat())),
            ),
            (direct.clone(), source(1, Reply::Bytes(MSI.to_vec()))),
            (format!("https://ghproxy.net/{original}"), source(1, Reply::Bytes(MSI.to_vec()))),
            (
                html,
                Source {
                    sample: Some(b"<html>gateway</html>".to_vec()),
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
        ]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let output = format!("{RUNTIME_APPLICATION_UPDATES_DIR_PATH}/source-test/{NAME}");
    let hash = format!("{:x}", Sha256::digest(MSI));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    downloadUpdatePackage(
        &original,
        &output,
        NAME,
        &context,
        HttpDownloadControl::new(),
        Some(&hash),
        move |event| sink.lock().unwrap().push(event),
    )
    .await
    .unwrap();
    assert_eq!(
        *host.downloads.lock().unwrap(),
        [preferred1, preferred2, direct]
    );
    assert_eq!(fixture.storage.readBytes(&output).unwrap(), MSI);
    assert_eq!(fixture.storage.pending.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.storage.discarded.load(Ordering::SeqCst), 2);
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
}

/// All probes are concurrent and cancellation closes every pending request before any package is written.
#[tokio::test]
async fn cancellation_stops_parallel_probes_without_starting_a_download() {
    let fixture = Fixture::new();
    let url = packageUrl();
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([
            (
                url.clone(),
                Source {
                    sample: None,
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
            (
                format!("https://gh-proxy.com/{url}"),
                Source {
                    sample: None,
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
        ]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let control = HttpDownloadControl::new();
    let mut pending = Box::pin(GithubReleaseUtil::downloadAndPrepareFullUpdateControlled(
        url,
        NAME.into(),
        &context,
        control.clone(),
        |_| {},
    ));
    assertPending(pending.as_mut());
    // Sequential ping checks one source at a time and stops immediately on cancel.
    assert_eq!(host.pending.lock().unwrap().len(), 1);
    assert_eq!(host.opened.load(Ordering::SeqCst), 1);
    control.cancel();
    assert_eq!(pending.await.unwrap_err(), "UPDATE_CANCELLED");
    assert!(host.pending.lock().unwrap().is_empty());
    assert!(host.downloads.lock().unwrap().is_empty());
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
    fixture.assertOnlyOtherTask();
}

/// Exhausted sources never publish a package whose hash disagrees with authenticated release metadata.
#[tokio::test]
async fn exhausted_corrupt_sources_leave_no_installable_package() {
    let fixture = Fixture::new();
    let url = packageUrl();
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([(url.clone(), source(1, Reply::Bytes([MSI, b"bad"].concat())))]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let output = format!("{RUNTIME_APPLICATION_UPDATES_DIR_PATH}/source-test/{NAME}");
    let error = downloadUpdatePackage(
        &url,
        &output,
        NAME,
        &context,
        HttpDownloadControl::new(),
        Some(&format!("{:x}", Sha256::digest(MSI))),
        |_| {},
    )
    .await
    .unwrap_err();
    assert!(error.starts_with("UPDATE_INTEGRITY:"));
    assert!(!fixture.storage.exists(&output).unwrap());
    assert_eq!(fixture.storage.discarded.load(Ordering::SeqCst), 1);
    fixture.assertOnlyOtherTask();
}

/// A Host deadline skips an unresponsive ping and falls through to the next fixed source.
#[tokio::test]
async fn host_deadline_closes_a_stalled_probe() {
    let fixture = Fixture::new();
    let url = packageUrl();
    let stalled = format!("https://gh-proxy.com/{url}");
    let healthy = format!("https://v4.gh-proxy.org/{url}");
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([
            (
                stalled.clone(),
                Source {
                    sample: None,
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
            (healthy.clone(), source(5, Reply::Bytes(MSI.to_vec()))),
        ]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let mut pending = Box::pin(crate::UpdateSources::ranked(
        &url,
        NAME,
        &context,
        HttpDownloadControl::new(),
        false,
    ));
    assertPending(pending.as_mut());
    assert_eq!(host.pending.lock().unwrap().len(), 1);
    host.clock.expire();
    let ranked = pending.await.unwrap();
    assert_eq!(ranked, vec![healthy]);
    assert!(host.pending.lock().unwrap().is_empty());
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
}

/// When every ping stalls past the host deadline, ranked fails without starting a download.
#[tokio::test]
async fn all_stalled_pings_fail_without_starting_download() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let fixture = Fixture::new();
    let url = packageUrl();
    let mut sources_map = BTreeMap::new();
    for mirror in crate::UpdateSources::downloadSources() {
        let candidate = if mirror == "direct" {
            url.clone()
        } else {
            format!("{mirror}{url}")
        };
        sources_map.insert(
            candidate,
            Source {
                sample: None,
                delay: 0,
                reply: Reply::Interrupted,
            },
        );
    }
    let host = Arc::new(SourcesHost {
        sources: sources_map,
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let mut future = Box::pin(crate::UpdateSources::ranked(
        &url,
        NAME,
        &context,
        HttpDownloadControl::new(),
        false,
    ));
    let waker = Waker::noop();
    let mut cx = Context::from_waker(&waker);
    let mut steps = 0;
    let result = loop {
        assert!(steps < 500, "stalled ping loop did not finish: opened={} pending={}", host.opened.load(Ordering::SeqCst), host.pending.lock().unwrap().len());
        steps += 1;
        host.clock.expire();
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            break result;
        }
    };
    let error = result.unwrap_err();
    assert!(error.contains("no reachable download source"), "{error}");
    assert!(host.pending.lock().unwrap().is_empty());
    assert!(host.downloads.lock().unwrap().is_empty());
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
}

/// An HTML gateway never passes the 8-byte magic ping even when it answers immediately.
#[tokio::test]
async fn html_ping_response_is_rejected_and_next_source_wins() {
    let fixture = Fixture::new();
    let url = packageUrl();
    let html = format!("https://gh-proxy.com/{url}");
    let mirror = format!("https://v4.gh-proxy.org/{url}");
    let host = Arc::new(SourcesHost {
        sources: BTreeMap::from([
            (
                html,
                Source {
                    sample: Some(b"<html>gateway</html>".to_vec()),
                    delay: 0,
                    reply: Reply::Interrupted,
                },
            ),
            (mirror.clone(), source(10, Reply::Bytes(MSI.to_vec()))),
        ]),
        ..Default::default()
    });
    let context = fixture
        .context
        .clone()
        .withHttpHost(host.clone())
        .withHostRuntimeTaskSchedulerHost(host.clock.clone());
    let ranked = crate::UpdateSources::ranked(
        &url,
        NAME,
        &context,
        HttpDownloadControl::new(),
        false,
    )
    .await
    .unwrap();
    assert_eq!(ranked, vec![mirror]);
    assert!(host.downloads.lock().unwrap().is_empty());
    assert_eq!(
        host.opened.load(Ordering::SeqCst),
        host.closed.load(Ordering::SeqCst)
    );
}

/// Downloads the public Android preview.48 delta through production ranking and checks its release hash.
#[tokio::test]
#[ignore = "requires an existing AvaEthan/nainazi preview.48 release with a real network"]
async fn public_preview48_android_update_uses_real_http_and_verified_patch() {
    let fixture = Fixture::new();
    let context = fixture
        .context
        .clone()
        .withHttpHost(Arc::new(operit_host_native_http::NativeHttpHost::new()))
        .withHostRuntimeTaskSchedulerHost(Arc::new(
            operit_host_native_scheduler::NativeHostRuntimeTaskSchedulerHost::new(),
        ));
    let base = "https://github.com/AvaEthan/nainazi/releases/download/v2.0.0-preview.48/";
    let manifestName = "operit2-app-android-arm64-v8a-2.0.0-preview.48.apk.update.json";
    let manifestUrl = format!("{base}{manifestName}");
    let sources = crate::UpdateSources::ranked(
        &manifestUrl,
        manifestName,
        &context,
        HttpDownloadControl::new(),
        false,
    )
    .await
    .unwrap();
    eprintln!("Reachable real manifest sources: {sources:#?}");
    let manifest = Arc::new(Mutex::new(Vec::new()));
    let sink = manifest.clone();
    crate::UpdateHttp::request(
        context.httpHost.clone().unwrap(),
        updateHttpRequest(&sources[0], "GET"),
        HttpDownloadControl::new(),
        move |event| {
            match event {
                UpdateHttpEvent::Head(head) => {
                    eprintln!("Real manifest GET status: {}", head.statusCode);
                    assert_eq!(head.statusCode, 200);
                }
                UpdateHttpEvent::Bytes(bytes) => sink.lock().unwrap().extend(bytes),
            }
            Ok(())
        },
    )
    .await
    .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&manifest.lock().unwrap()).unwrap();
    assert_eq!(manifest["version"], "2.0.0-preview.48");
    let patch = &manifest["patches"][0];
    let name = patch["assetName"].as_str().unwrap();
    let hash = patch["sha256"].as_str().unwrap();
    assert_eq!(
        hash,
        "65942315bf2ab468f2019ccbc354bd8e4e5a823f7e1b4d2aa729a49bc34aafe7"
    );
    let output = format!("{RUNTIME_APPLICATION_UPDATES_DIR_PATH}/live-source-test/{name}");
    downloadUpdatePackage(
        &format!("{base}{name}"),
        &output,
        name,
        &context,
        HttpDownloadControl::new(),
        Some(hash),
        |_| {},
    )
    .await
    .unwrap();
    let bytes = fixture.storage.readBytes(&output).unwrap();
    assert_eq!(bytes.len() as u64, patch["size"].as_u64().unwrap());
    assert_eq!(format!("{:x}", Sha256::digest(&bytes)), hash);
    eprintln!("Verified real patch: {} bytes, SHA-256 {hash}", bytes.len());
}
