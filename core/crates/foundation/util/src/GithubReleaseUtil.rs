use crate::UpdateHttp::{request as requestUpdateHttp, requestOptional, UpdateHttpEvent};
use operit_host_api::HostManager::{defaultHttpHost, HostManager};
use operit_host_api::{
    ApplicationUpdatePackage, HttpDownloadControl, HttpHost, HostRuntimeTaskSchedulerHost, HttpRequestData, RuntimeStorageHost,
    RuntimeStorageWriteSession, SystemOperationHost,
};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering as CmpOrdering;

const GITHUB_RELEASE_OWNER: &str = "AvaEthan";
const GITHUB_RELEASE_REPO: &str = "nainazi";
const GITHUB_PATCH_REPO: &str = "nainazi";
const GITHUB_RELEASE_PAGE_SIZE: usize = 30;
const GITHUB_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Clone, Default)]
/// Utility for GitHub release based full-update discovery and download.
pub struct GithubReleaseUtil;

#[derive(Debug, Clone, PartialEq, Eq)]
/// Release metadata for a downloadable full update.
pub struct ReleaseInfo {
    pub version: String,
    pub assetName: String,
    pub downloadUrl: String,
    pub releaseNotes: String,
    pub releasePageUrl: String,
    pub packageSha256: Option<String>,
    pub fullPackageAvailable: bool,
    pub patchAssetNames: Vec<String>,
    pub updateManifest: Option<ReleaseManifestAsset>,
}

/// GitHub-authenticated metadata for the selected package's incremental transfers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifestAsset {
    pub name: String,
    pub url: String,
    pub digest: String,
}

#[cfg(test)]
#[path = "GithubReleaseDownloadTests.rs"]
mod downloadTests;

#[derive(Debug, Clone, PartialEq, Eq)]
/// Product, platform, and architecture tuple used to select update assets.
pub struct FullUpdateTarget {
    pub product: String,
    pub platform: String,
    pub arch: String,
    macosInstallerType: Option<String>,
    windowsMsi: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of checking whether a full update is available.
pub enum FullUpdateStatus {
    Available(ReleaseInfo),
    UpToDate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Progress event emitted while preparing a full update package.
pub enum FullUpdateProgressEvent {
    StageChanged {
        stage: FullUpdateStage,
        message: String,
    },
    DownloadProgress {
        readBytes: u64,
        totalBytes: u64,
        speedBytesPerSec: u64,
    },
    PreparationProgress {
        phase: UpdatePreparationPhase,
        completedBytes: u64,
        totalBytes: u64,
    },
}

/// Identifies measurable local work separately from network transfer progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdatePreparationPhase {
    VerifyingBase,
    VerifyingPatch,
    ExpandingBase,
    VerifyingExpandedBase,
    ApplyingPatch,
    RestoringPackage,
    VerifyingPackage,
    SavingPackage,
}

impl UpdatePreparationPhase {
    /// Exposes stable phase identifiers to all clients without platform inference.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::VerifyingBase => "verifying_base",
            Self::VerifyingPatch => "verifying_patch",
            Self::ExpandingBase => "expanding_base",
            Self::VerifyingExpandedBase => "verifying_expanded_base",
            Self::ApplyingPatch => "applying_patch",
            Self::RestoringPackage => "restoring_package",
            Self::VerifyingPackage => "verifying_package",
            Self::SavingPackage => "saving_package",
        }
    }

    /// Names local stages for terminal clients without exposing container internals.
    pub fn label(self) -> &'static str {
        match self {
            Self::VerifyingBase => "Verifying original package",
            Self::VerifyingPatch => "Verifying update patch",
            Self::ExpandingBase => "Preparing original package",
            Self::VerifyingExpandedBase => "Verifying prepared files",
            Self::ApplyingPatch => "Applying update patch",
            Self::RestoringPackage => "Generating update package",
            Self::VerifyingPackage => "Verifying update package",
            Self::SavingPackage => "Saving update package",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// High-level stage of full update preparation.
pub enum FullUpdateStage {
    SelectingSource,
    DownloadingPackage,
    ReconstructingPackage,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedVersion {
    major: u64,
    minor: u64,
    patch: u64,
    prerelease: PreRelease,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreRelease {
    identifiers: Vec<PreReleaseIdentifier>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreReleaseIdentifier {
    Numeric(u64),
    Text(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Release channel used for full update selection.
pub enum FullUpdateChannel {
    Stable,
    Preview,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    body: Option<String>,
    html_url: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

#[allow(non_snake_case)]
impl GithubReleaseUtil {
    /// Checks GitHub releases asynchronously for a newer full update.
    pub async fn checkForFullUpdate(
        currentVersion: &str,
        target: FullUpdateTarget,
    ) -> Result<FullUpdateStatus, String> {
        Self::checkForFullUpdateWithAuthHeader(currentVersion, target, None).await
    }

    /// Checks GitHub releases asynchronously with an explicit authorization header.
    pub async fn checkForFullUpdateWithAuthHeader(
        currentVersion: &str,
        target: FullUpdateTarget,
        authorizationHeader: Option<String>,
    ) -> Result<FullUpdateStatus, String> {
        let current = parseVersion(currentVersion)?;
        let channel = channelForCurrentVersion(&current);
        let (release, patches) = if GITHUB_RELEASE_REPO == GITHUB_PATCH_REPO {
            let release = Self::findLatestReleaseInfo(
                GITHUB_RELEASE_OWNER, GITHUB_RELEASE_REPO, target.clone(), channel, authorizationHeader,
            ).await?;
            (release, None)
        } else {
            tokio::try_join!(
                Self::findLatestReleaseInfo(
                    GITHUB_RELEASE_OWNER, GITHUB_RELEASE_REPO, target.clone(), channel, authorizationHeader.clone(),
                ),
                Self::findLatestReleaseInfo(
                    GITHUB_RELEASE_OWNER, GITHUB_PATCH_REPO, target, channel, authorizationHeader,
                ),
            )?
        };
        let Some(releaseInfo) = mergeReleaseInfo(release, patches)? else {
            return Ok(FullUpdateStatus::UpToDate);
        };
        if Self::compareVersions(&releaseInfo.version, currentVersion)? > 0 {
            Ok(FullUpdateStatus::Available(releaseInfo))
        } else {
            Ok(FullUpdateStatus::UpToDate)
        }
    }

    /// Fetches the latest release info for a target asset and channel.
    pub async fn fetchLatestReleaseInfo(
        repoOwner: &str,
        repoName: &str,
        target: FullUpdateTarget,
        channel: FullUpdateChannel,
    ) -> Result<ReleaseInfo, String> {
        Self::fetchLatestReleaseInfoWithAuthHeader(repoOwner, repoName, target, channel, None).await
    }

    /// Fetches the latest release info with an explicit authorization header.
    pub async fn fetchLatestReleaseInfoWithAuthHeader(
        repoOwner: &str,
        repoName: &str,
        target: FullUpdateTarget,
        channel: FullUpdateChannel,
        authorizationHeader: Option<String>,
    ) -> Result<ReleaseInfo, String> {
        let targetAssetName = target.assetName()?;
        match Self::findLatestReleaseInfo(repoOwner, repoName, target, channel, authorizationHeader)
            .await?
        {
            Some(releaseInfo) => Ok(releaseInfo),
            None => Err(missingTargetAssetMessage(
                repoOwner,
                repoName,
                channel,
                &targetAssetName,
            )),
        }
    }

    /// Reads release pages asynchronously, trying static pointer and mirrors before direct API.
    async fn findLatestReleaseInfo(
        repoOwner: &str,
        repoName: &str,
        target: FullUpdateTarget,
        channel: FullUpdateChannel,
        authorizationHeader: Option<String>,
    ) -> Result<Option<ReleaseInfo>, String> {
        let cache_key = format!("{repoOwner}/{repoName}:{channel}:{:?}", target);
        if authorizationHeader.is_none() {
            if let cache = DISCOVERY_CACHE.get_or_init(|| Mutex::new(std::collections::BTreeMap::new())) {
                if let Some((at, info)) = cache.lock().ok().and_then(|m| m.get(&cache_key).cloned()) {
                    if at.elapsed() < DISCOVERY_CACHE_TTL {
                        return Ok(Some(info));
                    }
                }
            }
        }
        let result = findLatestReleaseInfoWithSources(
            defaultHttpHost(), repoOwner, repoName, target, channel, authorizationHeader.as_deref(),
        ).await?;
        if let Some(info) = &result {
            if authorizationHeader.is_none() {
                if let cache = DISCOVERY_CACHE.get_or_init(|| Mutex::new(std::collections::BTreeMap::new())) {
                    if let Ok(mut m) = cache.lock() {
                        m.insert(cache_key, (std::time::Instant::now(), info.clone()));
                    }
                }
            }
        }
        Ok(result)
    }

    /// Downloads into virtual runtime storage and returns its logical storage path.
    pub async fn downloadAndPrepareFullUpdateWithProgress<F>(
        packageUrl: String,
        packageFileName: String,
        context: &HostManager,
        onEvent: F,
    ) -> Result<String, String>
    where
        F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
    {
        Self::downloadAndPrepareFullUpdateControlled(
            packageUrl,
            packageFileName,
            context,
            HttpDownloadControl::new(),
            onEvent,
        )
        .await
    }

    /// The app, CLI and TUI share host HTTP, cancellation and package validation.
    pub async fn downloadAndPrepareFullUpdateControlled<F>(
        packageUrl: String,
        packageFileName: String,
        context: &HostManager,
        control: HttpDownloadControl,
        onEvent: F,
    ) -> Result<String, String>
    where
        F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
    {
        validateUpdatePackageSource(&packageUrl, &packageFileName)?;
        ensureDownloadActive(&control)?;
        let storage = context
            .runtimeStorageHost
            .clone()
            .ok_or("RuntimeStorageHost is required for updates")?;
        let attempt = format!(
            "{}/{}",
            crate::RuntimeStorageLayout::RUNTIME_APPLICATION_UPDATES_DIR_PATH,
            uuid::Uuid::new_v4()
        );
        if storage
            .exists(&attempt)
            .map_err(|error| error.to_string())?
        {
            return Err("Update attempt storage path already exists".into());
        }
        let mut cleanup = DownloadAttempt {
            storage,
            path: attempt.clone(),
            published: false,
        };
        let packageFile = format!("{attempt}/{packageFileName}");
        let events = Arc::new(onEvent);
        events(FullUpdateProgressEvent::StageChanged {
            stage: FullUpdateStage::DownloadingPackage,
            message: "Downloading full update package".into(),
        });
        ensureDownloadActive(&control)?;
        let progress = events.clone();
        downloadUpdatePackage(
            &packageUrl,
            &packageFile,
            &packageFileName,
            context,
            control.clone(),
            None,
            move |event| progress(event),
        )
        .await?;
        ensureDownloadActive(&control)?;
        events(FullUpdateProgressEvent::StageChanged {
            stage: FullUpdateStage::Ready,
            message: "Full update package is ready".into(),
        });
        ensureDownloadActive(&control)?;
        cleanup.published = true;
        Ok(packageFile)
    }

    /// Compares two semantic versions.
    pub fn compareVersions(v1: &str, v2: &str) -> Result<i32, String> {
        Ok(orderToI32(compareParsedVersions(
            &parseVersion(v1)?,
            &parseVersion(v2)?,
        )))
    }

    /// Determines the update channel associated with a version string.
    pub fn fullUpdateChannelForVersion(version: &str) -> Result<FullUpdateChannel, String> {
        Ok(channelForCurrentVersion(&parseVersion(version)?))
    }

    /// Loads one exact historical patch release through the caller's cancellable HTTP Host.
    pub(crate) async fn fetchPatchRelease(
        version: &str,
        assetName: &str,
        context: &HostManager,
        control: HttpDownloadControl,
    ) -> Result<Option<ReleaseInfo>, String> {
        parseVersion(version)?;
        let url = format!("{GITHUB_API_BASE}/repos/{GITHUB_RELEASE_OWNER}/{GITHUB_PATCH_REPO}/releases/tags/v{version}");
        let mut request = updateHttpRequest(&url, "GET");
        request
            .headers
            .push(("Accept".into(), "application/vnd.github+json".into()));
        let body = Arc::new(Mutex::new(Vec::new()));
        let sink = body.clone();
        let present = requestOptional(
            context
                .httpHost
                .clone()
                .ok_or("HttpHost is required for updates")?,
            request,
            control,
            move |event| {
                if let UpdateHttpEvent::Bytes(bytes) = event {
                    let mut body = sink.lock().map_err(|error| error.to_string())?;
                    if body.len().saturating_add(bytes.len()) > 4 * 1024 * 1024 {
                        return Err("Historical release metadata exceeds size limit".into());
                    }
                    body.extend_from_slice(&bytes);
                }
                Ok(())
            },
        )
        .await?;
        if !present {
            return Ok(None);
        }
        let release: GitHubRelease =
            serde_json::from_slice(&body.lock().map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        if release.draft {
            return Ok(None);
        }
        if release.tag_name != format!("v{version}") {
            return Err("Historical release tag disagrees with requested version".into());
        }
        validateReleaseChannelMarker(&release, &parseVersion(version)?)?;
        if !release
            .assets
            .iter()
            .any(|asset| asset.name == format!("{assetName}.update.json"))
        {
            return Ok(None);
        }
        releaseInfo(release, assetName.to_owned()).map(Some)
    }
}

/// Combines matching-version installers and patches while preserving newer package-only releases.
#[allow(non_snake_case)]
fn mergeReleaseInfo(
    release: Option<ReleaseInfo>,
    patches: Option<ReleaseInfo>,
) -> Result<Option<ReleaseInfo>, String> {
    let (mut release, patches) = match (release, patches) {
        (Some(release), Some(patches)) => (release, patches),
        (only, None) | (None, only) => return Ok(only),
    };
    match GithubReleaseUtil::compareVersions(&release.version, &patches.version)? {
        value if value < 0 => return Ok(Some(patches)),
        value if value > 0 => return Ok(Some(release)),
        _ => {}
    }
    if release.assetName != patches.assetName {
        return Err("Update repositories disagree on the target package".into());
    }
    if patches.updateManifest.is_some() {
        release.updateManifest = patches.updateManifest;
        release.patchAssetNames = patches.patchAssetNames;
    }
    Ok(Some(release))
}

#[allow(non_snake_case)]
impl FullUpdateTarget {
    /// Creates and validates a full-update target.
    pub fn new(product: &str, platform: &str, arch: &str) -> Result<Self, String> {
        validateTarget(product, platform, arch)?;
        Ok(Self {
            product: product.to_string(),
            platform: platform.to_string(),
            arch: arch.to_string(),
            macosInstallerType: None,
            windowsMsi: false,
        })
    }

    /// Resolves installation identity through the local system host.
    pub fn appForHost(host: &dyn SystemOperationHost) -> Result<Option<Self>, String> {
        host.applicationUpdateTarget()
            .map_err(|error| error.to_string())?
            .map(Self::fromApplicationTarget)
            .transpose()
    }

    /// Maps host-owned package identities to the shared release naming rules.
    pub fn fromApplicationTarget(
        target: operit_host_api::ApplicationUpdateTarget,
    ) -> Result<Self, String> {
        match target.package {
            ApplicationUpdatePackage::AndroidApk => Self::app("android", &target.arch),
            ApplicationUpdatePackage::WindowsZip => Self::app("windows", &target.arch),
            ApplicationUpdatePackage::WindowsMsi => {
                let mut result = Self::app("windows", &target.arch)?;
                if result.arch != "x86_64" {
                    return Err("Windows MSI releases are only available for x86_64".into());
                }
                result.windowsMsi = true;
                Ok(result)
            }
            ApplicationUpdatePackage::LinuxTarGz => Self::app("linux", &target.arch),
            ApplicationUpdatePackage::MacosPkg { buildType } => {
                Self::app("macos", &target.arch)?.withMacosInstaller(&buildType)
            }
        }
    }
    /// Creates an app update target for a platform and architecture.
    pub fn app(platform: &str, arch: &str) -> Result<Self, String> {
        Self::new("app", platform, arch)
    }

    /// Selects the matching signed macOS installer instead of the legacy ZIP.
    pub fn withMacosInstaller(mut self, buildType: &str) -> Result<Self, String> {
        if self.product != "app"
            || self.platform != "macos"
            || !matches!(buildType, "sandbox" | "unsandbox")
        {
            return Err(format!("Invalid macOS App installer type: {buildType}"));
        }
        self.macosInstallerType = Some(buildType.to_string());
        Ok(self)
    }

    /// Builds the release asset name for the installed package version.
    pub fn assetName(&self) -> Result<String, String> {
        self.assetNameForVersion(env!("CARGO_PKG_VERSION"))
    }

    /// Builds the exact release filename from its full semantic version.
    pub fn assetNameForVersion(&self, releaseVersion: &str) -> Result<String, String> {
        validateTarget(&self.product, &self.platform, &self.arch)?;
        parseVersion(releaseVersion)?;
        let arch = match (self.product.as_str(), self.platform.as_str()) {
            ("app", "macos") => "universal",
            _ => self.arch.as_str(),
        };
        if let Some(buildType) = &self.macosInstallerType {
            return Ok(format!(
                "operit2-app-macos-universal-{buildType}-{}.pkg",
                releaseVersion.trim().trim_start_matches('v'),
            ));
        }
        Ok(format!(
            "operit2-{}-{}-{}-{}.{}",
            self.product,
            self.platform,
            arch,
            releaseVersion.trim().trim_start_matches('v'),
            if self.windowsMsi {
                "msi"
            } else {
                packageExtension(&self.product, &self.platform)?
            }
        ))
    }
}

/// Validates supported product, platform, and architecture tuples.
#[allow(non_snake_case)]
fn validateTarget(product: &str, platform: &str, arch: &str) -> Result<(), String> {
    match product {
        "app" | "cli" => {}
        _ => return Err(format!("Unsupported update product: {product}")),
    }
    match platform {
        "windows" | "linux" | "macos" | "android" | "ios" | "ohos" => {}
        _ => return Err(format!("Unsupported update platform: {platform}")),
    }
    if product == "cli" && matches!(platform, "android" | "ios" | "ohos") {
        return Err(format!(
            "Operit2 CLI update assets are not published for {platform}"
        ));
    }
    match platform {
        "ios" | "ohos" => match arch {
            "arm64" => Ok(()),
            _ => Err(format!("Unsupported {platform} update arch: {arch}")),
        },
        "macos" if product == "app" && arch == "universal" => Ok(()),
        "android" => match arch {
            "arm64-v8a" | "armeabi-v7a" | "x86_64" => Ok(()),
            _ => Err(format!("Unsupported Android update arch: {arch}")),
        },
        "windows" | "linux" | "macos" => match arch {
            "x86_64" | "aarch64" => Ok(()),
            _ => Err(format!("Unsupported desktop update arch: {arch}")),
        },
        _ => Err(format!("Unsupported update platform: {platform}")),
    }
}

/// Returns the extension used by the platform packaging entry point.
#[allow(non_snake_case)]
fn packageExtension(product: &str, platform: &str) -> Result<&'static str, String> {
    match (product, platform) {
        ("app", "android") => Ok("apk"),
        ("app", "ohos") => Ok("hap"),
        ("app", "windows" | "macos" | "ios") | ("cli", "windows") => Ok("zip"),
        ("app", "linux") | ("cli", "linux" | "macos") => Ok("tar.gz"),
        _ => Err(format!("Unsupported update target: {product}/{platform}")),
    }
}

#[allow(non_snake_case)]
fn validatePackageFileName(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Update package file name is empty".to_string());
    }
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return Err(format!("Invalid update package file name: {name}"));
    }
    Ok(())
}

#[allow(non_snake_case)]
fn parseVersion(v: &str) -> Result<ParsedVersion, String> {
    let s = v.trim().trim_start_matches('v');
    if s.is_empty() {
        return Err("Version is empty".to_string());
    }
    let (without_build, build) = splitOnceOptional(s, '+')?;
    if let Some(build) = build {
        validateBuildMetadata(build)?;
    }
    // semver prerelease identifiers may themselves contain '-' (e.g. the fork's
    // per-run tags 2.0.0-rc.2-b2087.12), so only the first '-' separates core.
    let (core, prerelease) = match without_build.split_once('-') {
        Some((core, rest)) => (core, Some(rest)),
        None => (without_build, None),
    };
    let coreParts = core.split('.').collect::<Vec<_>>();
    if coreParts.len() != 3 {
        return Err(format!("Version must use major.minor.patch: {v}"));
    }
    Ok(ParsedVersion {
        major: parseNumericIdentifier(coreParts[0], "major")?,
        minor: parseNumericIdentifier(coreParts[1], "minor")?,
        patch: parseNumericIdentifier(coreParts[2], "patch")?,
        prerelease: parsePreRelease(prerelease)?,
    })
}

#[allow(non_snake_case)]
fn splitOnceOptional(value: &str, separator: char) -> Result<(&str, Option<&str>), String> {
    let mut parts = value.split(separator);
    let first = parts
        .next()
        .ok_or_else(|| "Version parser received an empty segment".to_string())?;
    let second = parts.next();
    if parts.next().is_some() {
        return Err(format!(
            "Version contains more than one '{separator}' separator: {value}"
        ));
    }
    Ok((first, second))
}

#[allow(non_snake_case)]
fn parseNumericIdentifier(value: &str, name: &str) -> Result<u64, String> {
    if value.is_empty() {
        return Err(format!("Version {name} number is empty"));
    }
    if value.len() > 1 && value.starts_with('0') {
        return Err(format!("Version {name} number has a leading zero: {value}"));
    }
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("Version {name} number is not numeric: {value}"));
    }
    value
        .parse::<u64>()
        .map_err(|error| format!("Version {name} number is invalid: {error}"))
}

#[allow(non_snake_case)]
fn parsePreRelease(value: Option<&str>) -> Result<PreRelease, String> {
    let Some(value) = value else {
        return Ok(PreRelease {
            identifiers: Vec::new(),
        });
    };
    if value.is_empty() {
        return Err("Version prerelease segment is empty".to_string());
    }
    let mut identifiers = Vec::new();
    for item in value.split('.') {
        if item.is_empty() {
            return Err(format!("Version prerelease identifier is empty: {value}"));
        }
        if !item
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(format!(
                "Version prerelease identifier contains invalid characters: {item}"
            ));
        }
        if item.bytes().all(|byte| byte.is_ascii_digit()) {
            identifiers.push(PreReleaseIdentifier::Numeric(parseNumericIdentifier(
                item,
                "prerelease",
            )?));
        } else {
            identifiers.push(PreReleaseIdentifier::Text(item.to_string()));
        }
    }
    Ok(PreRelease { identifiers })
}

#[allow(non_snake_case)]
fn validateBuildMetadata(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("Version build metadata is empty".to_string());
    }
    for item in value.split('.') {
        if item.is_empty() {
            return Err(format!(
                "Version build metadata identifier is empty: {value}"
            ));
        }
        if !item
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(format!(
                "Version build metadata identifier contains invalid characters: {item}"
            ));
        }
    }
    Ok(())
}

#[allow(non_snake_case)]
fn compareParsedVersions(left: &ParsedVersion, right: &ParsedVersion) -> CmpOrdering {
    left.major
        .cmp(&right.major)
        .then_with(|| left.minor.cmp(&right.minor))
        .then_with(|| left.patch.cmp(&right.patch))
        .then_with(|| comparePreRelease(&left.prerelease, &right.prerelease))
}

#[allow(non_snake_case)]
fn comparePreRelease(left: &PreRelease, right: &PreRelease) -> CmpOrdering {
    if left.identifiers.is_empty() && right.identifiers.is_empty() {
        return CmpOrdering::Equal;
    }
    if left.identifiers.is_empty() {
        return CmpOrdering::Greater;
    }
    if right.identifiers.is_empty() {
        return CmpOrdering::Less;
    }
    let pairCount = left.identifiers.len().min(right.identifiers.len());
    for index in 0..pairCount {
        let order =
            comparePreReleaseIdentifier(&left.identifiers[index], &right.identifiers[index]);
        if order != CmpOrdering::Equal {
            return order;
        }
    }
    left.identifiers.len().cmp(&right.identifiers.len())
}

#[allow(non_snake_case)]
fn comparePreReleaseIdentifier(
    left: &PreReleaseIdentifier,
    right: &PreReleaseIdentifier,
) -> CmpOrdering {
    match (left, right) {
        (PreReleaseIdentifier::Numeric(left), PreReleaseIdentifier::Numeric(right)) => {
            left.cmp(right)
        }
        (PreReleaseIdentifier::Numeric(_), PreReleaseIdentifier::Text(_)) => CmpOrdering::Less,
        (PreReleaseIdentifier::Text(_), PreReleaseIdentifier::Numeric(_)) => CmpOrdering::Greater,
        (PreReleaseIdentifier::Text(left), PreReleaseIdentifier::Text(right)) => left.cmp(right),
    }
}

#[allow(non_snake_case)]
fn orderToI32(order: CmpOrdering) -> i32 {
    match order {
        CmpOrdering::Less => -1,
        CmpOrdering::Equal => 0,
        CmpOrdering::Greater => 1,
    }
}

#[allow(non_snake_case)]
fn channelForCurrentVersion(version: &ParsedVersion) -> FullUpdateChannel {
    if version.prerelease.identifiers.is_empty() {
        FullUpdateChannel::Stable
    } else {
        FullUpdateChannel::Preview
    }
}

#[allow(non_snake_case)]
fn channelForReleaseVersion(version: &ParsedVersion) -> FullUpdateChannel {
    channelForCurrentVersion(version)
}

#[allow(non_snake_case)]
fn channelAccepts(current: FullUpdateChannel, release: FullUpdateChannel) -> bool {
    match current {
        FullUpdateChannel::Stable => release == FullUpdateChannel::Stable,
        FullUpdateChannel::Preview => true,
    }
}

#[allow(non_snake_case)]
fn validateReleaseChannelMarker(
    release: &GitHubRelease,
    parsed: &ParsedVersion,
) -> Result<(), String> {
    let isPrereleaseVersion = !parsed.prerelease.identifiers.is_empty();
    if isPrereleaseVersion && !release.prerelease {
        return Err(format!(
            "Release {} has a prerelease tag but is not marked prerelease on GitHub",
            release.tag_name
        ));
    }
    if !isPrereleaseVersion && release.prerelease {
        return Err(format!(
            "Release {} has a stable tag but is marked prerelease on GitHub",
            release.tag_name
        ));
    }
    Ok(())
}

const UPDATE_POINTER_TAG: &str = "update-meta";
const UPDATE_POINTER_ASSET: &str = "operit2-update-meta.json";
const METADATA_MAX_BYTES: usize = 4 * 1024 * 1024;
const METADATA_MIRRORS: &[&str] = &["https://gh-proxy.org/", "https://gh-proxy.com/", "https://v4.gh-proxy.org/"];
fn metadataPointerUrl() -> String {
    format!(
        "https://github.com/{GITHUB_RELEASE_OWNER}/{GITHUB_RELEASE_REPO}/releases/download/{UPDATE_POINTER_TAG}/{UPDATE_POINTER_ASSET}"
    )
}

/// Ordered discovery URLs: mirror/direct static pointer first, then mirror API, direct API last.
fn metadataDiscoverySources(channel: FullUpdateChannel, apiPageUrl: &str, officialRepo: bool) -> Vec<String> {
    let _ = channel;
    if !officialRepo {
        return vec![apiPageUrl.to_owned()];
    }
    let pointer = metadataPointerUrl();
    let mut result = Vec::new();
    // Top 2 mirrors for the static pointer, then direct GitHub pointer, then one mirror API and direct API.
    for prefix in METADATA_MIRRORS.iter().take(2) {
        result.push(format!("{prefix}{pointer}"));
    }
    result.push(pointer);
    for prefix in METADATA_MIRRORS.iter().take(1) {
        result.push(format!("{prefix}{apiPageUrl}"));
    }
    if !result.iter().any(|url| url == apiPageUrl) {
        result.push(apiPageUrl.to_owned());
    }
    result
}

/// Selects latest release from static pointer (one release object or {"releases":[...]}),
/// rejecting any asset URL outside this project's official GitHub release assets.
fn validateReleaseInfoUrls(info: &ReleaseInfo) -> Result<(), String> {
    validateUpdatePackageSource(&info.downloadUrl, &info.assetName)
        .map_err(|error| format!("Update package URL rejected: {error}"))?;
    if let Some(manifest) = &info.updateManifest {
        validateUpdatePackageSource(&manifest.url, &manifest.name)
            .map_err(|error| format!("Update manifest URL rejected: {error}"))?;
    }
    Ok(())
}

fn selectFromPointerDocument(
    bytes: &[u8],
    target: &FullUpdateTarget,
    channel: FullUpdateChannel,
) -> Result<Option<ReleaseInfo>, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("Invalid update pointer JSON: {error}"))?;
    let releases_value = if value.is_array() {
        value
    } else if let Some(arr) = value.get("releases").and_then(|r| r.as_array()) {
        serde_json::Value::Array(arr.clone())
    } else {
        serde_json::Value::Array(vec![value])
    };
    let releases: Vec<GitHubRelease> = serde_json::from_value(releases_value)
        .map_err(|error| format!("Invalid update pointer release entry: {error}"))?;
    let selected = selectLatestReleaseInfo(releases, target, channel)?;
    if let Some(info) = &selected {
        validateReleaseInfoUrls(info)?;
    }
    Ok(selected)
}

async fn fetchMetadataBytes(
    http: &Arc<dyn HttpHost>,
    url: &str,
    authorizationHeader: Option<&str>,
) -> Result<Vec<u8>, String> {
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 5;
    request.readTimeoutSeconds = 8;
    request.headers = vec![
        ("User-Agent".into(), "Operit-MCP-Client".into()),
        ("Accept".into(), "application/vnd.github.v3+json".into()),
    ];
    if url.contains("releases/download/") {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        request.url = format!("{url}?ts={stamp}");
    }
    if let Some(header) = authorizationHeader {
        if url.starts_with(GITHUB_API_BASE) {
            request.headers.push(("Authorization".into(), header.to_string()));
        }
    }
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let body = bytes.clone();
    requestUpdateHttp(http.clone(), request, HttpDownloadControl::new(), move |event| {
        if let UpdateHttpEvent::Bytes(chunk) = event {
            let mut bytes = body.lock().map_err(|error| error.to_string())?;
            if bytes.len().saturating_add(chunk.len()) > METADATA_MAX_BYTES {
                return Err("Release metadata exceeds the response size limit".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(())
    }).await?;
    let out = bytes.lock().map_err(|error| error.to_string())?.clone();
    Ok(out)
}

static DISCOVERY_CACHE: std::sync::OnceLock<Mutex<std::collections::BTreeMap<String, (std::time::Instant, ReleaseInfo)>>> = std::sync::OnceLock::new();
const DISCOVERY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

async fn findLatestReleaseInfoWithSources(
    http: Arc<dyn HttpHost>,
    repoOwner: &str,
    repoName: &str,
    target: FullUpdateTarget,
    channel: FullUpdateChannel,
    authorizationHeader: Option<&str>,
) -> Result<Option<ReleaseInfo>, String> {
    let directApiUrl = format!(
        "{GITHUB_API_BASE}/repos/{repoOwner}/{repoName}/releases?page=1&per_page={GITHUB_RELEASE_PAGE_SIZE}"
    );
    let sources = metadataDiscoverySources(channel, &directApiUrl, repoOwner == GITHUB_RELEASE_OWNER && repoName == GITHUB_RELEASE_REPO);
    let mut errors: Vec<String> = Vec::new();
    let mut completedWithoutMatch = false;
    let usePointer = repoOwner == GITHUB_RELEASE_OWNER && repoName == GITHUB_RELEASE_REPO;

    for url in &sources {
        let isDirectApi = url.starts_with(GITHUB_API_BASE);
        let isPointer = !isDirectApi && url.contains(UPDATE_POINTER_ASSET);
        if isPointer && !usePointer {
            continue;
        }
        if isPointer {
            match fetchMetadataBytes(&http, url, authorizationHeader).await {
                Ok(bytes) => match selectFromPointerDocument(&bytes, &target, channel) {
                    Ok(Some(info)) => {
                        crate::AppLogger::AppLogger::i(
                            "ApplicationUpdate",
                            &format!("Resolved {} from static pointer ({})", info.version, url),
                        );
                        return Ok(Some(info));
                    }
                    Ok(None) => errors.push(format!("{url}: no matching channel entry in pointer")),
                    Err(error) => errors.push(format!("{url}: {error}")),
                },
                Err(error) => errors.push(format!("{url}: {error}")),
            }
        } else {
            let mut page = 1;
            loop {
                let page_url = if isDirectApi {
                    format!("{GITHUB_API_BASE}/repos/{repoOwner}/{repoName}/releases?page={page}&per_page={GITHUB_RELEASE_PAGE_SIZE}")
                } else if let Some((prefix, _)) = url.split_once(GITHUB_API_BASE) {
                    format!("{prefix}{GITHUB_API_BASE}/repos/{repoOwner}/{repoName}/releases?page={page}&per_page={GITHUB_RELEASE_PAGE_SIZE}")
                } else {
                    break;
                };
                let bytes = match fetchMetadataBytes(&http, &page_url, authorizationHeader).await {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        errors.push(format!("{page_url}: {error}"));
                        break;
                    }
                };
                let releases: Vec<GitHubRelease> = match serde_json::from_slice(&bytes) {
                    Ok(releases) => releases,
                    Err(error) => {
                        errors.push(format!("{page_url}: invalid releases JSON: {error}"));
                        break;
                    }
                };
                if releases.is_empty() {
                    if isDirectApi {
                        return Ok(None);
                    }
                    errors.push(format!("{page_url}: mirror returned empty release list"));
                    break;
                }
                let batch_len = releases.len();
                match selectLatestReleaseInfo(releases, &target, channel) {
                    Ok(Some(info)) => match validateReleaseInfoUrls(&info) {
                        Ok(()) => return Ok(Some(info)),
                        Err(error) => {
                            errors.push(format!("{page_url}: rejected untrusted download URL: {error}"));
                            break;
                        }
                    },
                    Ok(None) => {}
                    Err(error) => {
                        errors.push(format!("{page_url}: {error}"));
                        break;
                    }
                }
                if batch_len < GITHUB_RELEASE_PAGE_SIZE {
                    if isDirectApi { completedWithoutMatch = true; }
                    break;
                }
                if page >= 10 {
                    break;
                }
                page += 1;
            }
        }
    }
    if completedWithoutMatch {
        return Ok(None);
    }
    let summary = if errors.is_empty() {
        "all configured sources returned errors or no result".to_string()
    } else {
        errors.join("; ")
    };
    crate::AppLogger::AppLogger::w(
        "ApplicationUpdate",
        &format!("All update metadata sources failed: {summary}"),
    );
    Err(format!("{repoOwner}/{repoName}: all update sources failed ({summary})"))
}

/// Loads older release pages only until a compatible target package is found.
#[allow(non_snake_case)]
async fn selectLatestReleaseInfoFromPages<F, Fut>(
    target: &FullUpdateTarget,
    channel: FullUpdateChannel,
    mut fetchPage: F,
) -> Result<Option<ReleaseInfo>, String>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<GitHubRelease>, String>>,
{
    let mut page = 1;
    loop {
        let batch = fetchPage(page).await?;
        let isLastPage = batch.len() < GITHUB_RELEASE_PAGE_SIZE;
        if let Some(release) = selectLatestReleaseInfo(batch, target, channel)? {
            return Ok(Some(release));
        }
        if isLastPage {
            return Ok(None);
        }
        page += 1;
    }
}

/// Selects the newest release containing the exact full asset or its authenticated manifest.
#[allow(non_snake_case)]
fn selectLatestReleaseInfo(
    releases: Vec<GitHubRelease>,
    target: &FullUpdateTarget,
    channel: FullUpdateChannel,
) -> Result<Option<ReleaseInfo>, String> {
    let mut selected: Option<(ParsedVersion, GitHubRelease, String)> = None;
    for release in releases {
        if release.draft {
            continue;
        }
        let expectedAssetName = match target.assetNameForVersion(&release.tag_name) {
            Ok(name) => name,
            Err(error) => {
                crate::AppLogger::AppLogger::w(
                    "ApplicationUpdate",
                    &format!("Skipping release {}: {error}", release.tag_name),
                );
                continue;
            }
        };
        let hasPackage = release
            .assets
            .iter()
            .any(|asset| asset.name == expectedAssetName);
        let hasManifest = release
            .assets
            .iter()
            .any(|asset| asset.name == format!("{expectedAssetName}.update.json"));
        if !hasPackage && !hasManifest {
            continue;
        };
        let parsed = match parseVersion(&release.tag_name) {
            Ok(parsed) => parsed,
            Err(error) => {
                crate::AppLogger::AppLogger::w(
                    "ApplicationUpdate",
                    &format!("Skipping release {}: {error}", release.tag_name),
                );
                continue;
            }
        };
        if let Err(error) = validateReleaseChannelMarker(&release, &parsed) {
            crate::AppLogger::AppLogger::w(
                "ApplicationUpdate",
                &format!("Skipping release {}: {error}", release.tag_name),
            );
            continue;
        }
        if !channelAccepts(channel, channelForReleaseVersion(&parsed)) {
            continue;
        }
        let replace = match selected.as_ref() {
            Some((selectedVersion, _, _)) => {
                compareParsedVersions(&parsed, selectedVersion) == CmpOrdering::Greater
            }
            None => true,
        };
        if replace {
            selected = Some((parsed, release, expectedAssetName));
        }
    }
    selected
        .map(|(_, release, assetName)| releaseInfo(release, assetName))
        .transpose()
}

/// Converts a validated release and exact platform asset into authenticated transfer metadata.
#[allow(non_snake_case)]
fn releaseInfo(latestRelease: GitHubRelease, assetName: String) -> Result<ReleaseInfo, String> {
    let packageAsset = latestRelease
        .assets
        .iter()
        .find(|asset| asset.name == assetName);
    let manifestName = format!("{assetName}.update.json");
    let updateManifest = latestRelease
        .assets
        .iter()
        .find(|asset| asset.name == manifestName)
        .map(|asset| ReleaseManifestAsset {
            name: asset.name.clone(),
            url: asset.browser_download_url.clone(),
            digest: asset.digest.clone().unwrap_or_default(),
        });
    let downloadUrl = match packageAsset {
        Some(asset) => asset.browser_download_url.clone(),
        None => updateManifest
            .as_ref()
            .ok_or("Update manifest is missing")?
            .url
            .strip_suffix(".update.json")
            .ok_or("Invalid manifest asset download URL")?
            .to_owned(),
    };
    let patchPrefix = format!("{assetName}.from-");
    Ok(ReleaseInfo {
        version: latestRelease.tag_name.trim_start_matches('v').to_string(),
        assetName,
        downloadUrl,
        releaseNotes: latestRelease.body.unwrap_or_default(),
        releasePageUrl: latestRelease.html_url,
        packageSha256: packageAsset.and_then(|asset| asset.digest.clone()),
        fullPackageAvailable: packageAsset.is_some(),
        patchAssetNames: latestRelease
            .assets
            .iter()
            .filter(|asset| {
                asset.name.starts_with(&patchPrefix) && asset.name.ends_with(".patch.gz")
            })
            .map(|asset| asset.name.clone())
            .collect(),
        updateManifest,
    })
}

#[allow(non_snake_case)]
fn missingTargetAssetMessage(
    repoOwner: &str,
    repoName: &str,
    channel: FullUpdateChannel,
    targetAssetName: &str,
) -> String {
    format!("No {channel} release found for {repoOwner}/{repoName} asset {targetAssetName}")
}

impl std::fmt::Display for FullUpdateChannel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FullUpdateChannel::Stable => formatter.write_str("stable"),
            FullUpdateChannel::Preview => formatter.write_str("preview"),
        }
    }
}

/// Rejects cancellation before opening or publishing a package.
pub(crate) fn ensureDownloadActive(control: &HttpDownloadControl) -> Result<(), String> {
    if control.isCancelled() {
        Err("UPDATE_CANCELLED".into())
    } else {
        Ok(())
    }
}

pub(crate) struct DownloadAttempt {
    pub(crate) storage: Arc<dyn RuntimeStorageHost>,
    pub(crate) path: String,
    pub(crate) published: bool,
}
impl Drop for DownloadAttempt {
    /// Removes only this attempt on errors, cancellation or a dropped future.
    fn drop(&mut self) {
        if !self.published {
            let _ = self.storage.delete(&self.path, true);
        }
    }
}

/// Validates the release source before creating a native file. Shared by app and CLI downloads.
pub(crate) fn validateUpdatePackageSource(url: &str, name: &str) -> Result<(), String> {
    validatePackageFileName(name)?;
    let path = [GITHUB_RELEASE_REPO, GITHUB_PATCH_REPO]
        .iter()
        .find_map(|repo| {
            url.strip_prefix(&format!(
                "https://github.com/{GITHUB_RELEASE_OWNER}/{repo}/releases/download/"
            ))
        })
        .ok_or("Update URL must reference this project's HTTPS release assets")?;
    let (tag, asset) = path.split_once('/').ok_or("Missing release tag/asset")?;
    if tag.is_empty() || asset != name || !name.starts_with("operit2-") || name.contains(['?', '#'])
    {
        return Err("Invalid update release asset".into());
    }
    Ok(())
}

/// Rejects HTML error pages and mismatched archives before any installer sees them.
pub(crate) fn validateDownloadedUpdatePackage(prefix: &[u8], name: &str) -> Result<(), String> {
    let length = if name.ends_with(".msi") { 8 } else { 4 };
    if prefix.len() < length {
        return Err("Downloaded update package is too short".into());
    }
    let valid = if name.ends_with(".pkg") {
        prefix[..4] == *b"xar!"
    } else if name.ends_with(".msi") {
        prefix[..8] == [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]
    } else if name.ends_with(".tar.gz") || name.ends_with(".patch.gz") {
        prefix[..2] == [0x1f, 0x8b]
    } else if [".zip", ".apk", ".hap", ".ipa"]
        .iter()
        .any(|ext| name.ends_with(ext))
    {
        prefix[..4] == *b"PK\x03\x04"
    } else {
        false
    };
    if valid {
        Ok(())
    } else {
        Err("Downloaded content is not a valid update package".into())
    }
}

/// Builds update network policy once for requests routed through Host HTTP.
pub(crate) fn updateHttpRequest(url: &str, method: &str) -> HttpRequestData {
    HttpRequestData {
        tlsProfile: None,
        url: url.into(),
        method: method.into(),
        headers: vec![("User-Agent".into(), "Operit".into())],
        body: Vec::new(),
        formFields: Vec::new(),
        fileParts: Vec::new(),
        connectTimeoutSeconds: 30,
        readTimeoutSeconds: 120,
        followRedirects: true,
        ignoreSsl: false,
        proxyHost: String::new(),
        proxyPort: 0,
    }
}

struct StagedUpdate {
    writer: Option<Box<dyn RuntimeStorageWriteSession>>,
    prefix: Vec<u8>,
    received: u64,
    total: u64,
    hash: Sha256,
}
impl Drop for StagedUpdate {
    /// Explicitly discards uncommitted data on every Host, including browser storage.
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = writer.discard();
        }
    }
}

/// Commits complete transfers; signed containers receive header checks and patches are verified during reconstruction.
pub(crate) async fn downloadUpdatePackage<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    expectedHash: Option<&str>,
    onEvent: F,
) -> Result<(), String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    downloadUpdatePackageFromSource(url, out, name, context, control, expectedHash, None, onEvent).await
}

/// Uses only the pinned source when the user explicitly selects a transport.
pub(crate) async fn downloadUpdatePackageFromSource<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    expectedHash: Option<&str>,
    source: Option<&str>,
    onEvent: F,
) -> Result<(), String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    downloadPackageResource(
        url,
        out,
        name,
        context,
        control,
        false,
        expectedHash,
        source,
        onEvent,
    )
    .await
    .map(|_| ())
}

/// Downloads an optional patch while distinguishing removal from failed transfers.
pub(crate) async fn downloadOptionalUpdatePackage<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    expectedHash: Option<&str>,
    source: Option<&str>,
    onEvent: F,
) -> Result<bool, String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    downloadPackageResource(
        url,
        out,
        name,
        context,
        control,
        true,
        expectedHash,
        source,
        onEvent,
    )
    .await
}

/// Selects the fastest measured source and discards failed attempts before trying the next one.
async fn downloadPackageResource<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    optional: bool,
    expectedHash: Option<&str>,
    source: Option<&str>,
    onEvent: F,
) -> Result<bool, String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    let events = Arc::new(onEvent);
    let selecting = || {
        events(FullUpdateProgressEvent::StageChanged {
            stage: FullUpdateStage::SelectingSource,
            message: "Automatically selecting a download source".into(),
        })
    };
    let sources = match source {
        Some(source) => vec![crate::UpdateSources::selectedUrl(url, name, source)?],
        None => {
            selecting();
            crate::UpdateSources::ranked(url, name, context, control.clone(), optional).await?
        }
    };
    let mut lastError = None;
    let mut absent = sources.is_empty();
    let canParallel = !name.ends_with(".update.json");
    for candidate in sources {
        ensureDownloadActive(&control)?;
        events(FullUpdateProgressEvent::StageChanged {
            stage: FullUpdateStage::DownloadingPackage,
            message: "Downloading update".into(),
        });
        crate::AppLogger::AppLogger::i(
            "ApplicationUpdate",
            &format!("Trying download source: {candidate}"),
        );
        if canParallel {
            let progress = events.clone();
            match downloadParallelFromSource(
                &candidate,
                out,
                name,
                context,
                control.clone(),
                expectedHash,
                move |event| progress(event),
            )
            .await
            {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    crate::AppLogger::AppLogger::i(
                        "ApplicationUpdate",
                        &format!("Ranged segments unavailable; falling back to single stream: {candidate}"),
                    );
                }
                Err(error) if error == "UPDATE_CANCELLED" || control.isCancelled() => {
                    cleanupParallelParts(context, out);
                    return Err("UPDATE_CANCELLED".into());
                }
                Err(error) => {
                    crate::AppLogger::AppLogger::w(
                        "ApplicationUpdate",
                        &format!("Parallel download failed; trying single stream on this source: {candidate}: {error}"),
                    );
                    cleanupParallelParts(context, out);
                }
            }
        }
        let progress = events.clone();
        match downloadPackageFromSource(
            &candidate,
            out,
            name,
            context,
            control.clone(),
            optional,
            expectedHash,
            move |event| progress(event),
        )
        .await
        {
            Ok(true) => return Ok(true),
            Ok(false) => absent = true,
            Err(error) => {
                ensureDownloadActive(&control)?;
                crate::AppLogger::AppLogger::w(
                    "ApplicationUpdate",
                    &format!("Download source failed: {candidate}: {error}"),
                );
                lastError = Some(error);
            }
        }
        if source.is_none() {
            selecting();
        }
    }
    ensureDownloadActive(&control)?;
    if let Some(error) = lastError {
        return Err(error);
    }
    if optional && absent {
        return Ok(false);
    }
    Err("No download source could provide the update".into())
}

const DOWNLOAD_WINDOW_MS: u64 = 45_000;
const MIN_DOWNLOAD_BYTES_PER_SEC: u64 = 16 * 1024;
/// Parallel range transfer: 8 connections, resumable segments, slow-segment reconnect.
const PARALLEL_MIN_PACKAGE_BYTES: u64 = 4 * 1024 * 1024;
const PARALLEL_MAX_SEGMENTS: usize = 8;
const PARALLEL_TARGET_PART_BYTES: u64 = 4 * 1024 * 1024;
const PARALLEL_MIN_PART_BYTES: u64 = 512 * 1024;
const SEGMENT_MAX_RETRIES: usize = 4;
const SEGMENT_SLOW_WINDOW_MS: u64 = 15_000;
const SEGMENT_MIN_BYTES_PER_SEC: u64 = 128 * 1024;

struct DownloadThroughputWindow {
    windowStartMs: u64,
    windowStartBytes: u64,
}

/// Flags a sustained trickle below 16 KiB/s over a full 45-second window.
/// Silence between chunks is bounded separately by readTimeoutSeconds.
fn isDownloadWindowTooSlow(
    window: &mut DownloadThroughputWindow,
    now: u64,
    received: u64,
) -> bool {
    let elapsed = now.saturating_sub(window.windowStartMs);
    if elapsed < DOWNLOAD_WINDOW_MS {
        return false;
    }
    let delta = received.saturating_sub(window.windowStartBytes);
    let bytesPerSec = delta.saturating_mul(1000) / elapsed.max(1);
    window.windowStartMs = now;
    window.windowStartBytes = received;
    bytesPerSec < MIN_DOWNLOAD_BYTES_PER_SEC
}

/// Deletes staged part files for this package only.
fn cleanupParallelParts(context: &HostManager, out: &str) {
    if let Some(storage) = context.runtimeStorageHost.as_ref() {
        let _ = storage.delete(&format!("{out}.parts"), true);
    }
}

/// Reads a bounded slice from committed runtime storage.
fn readPartSlice(
    storage: &dyn RuntimeStorageHost,
    path: &str,
    offset: u64,
    length: usize,
) -> Result<Vec<u8>, String> {
    storage
        .readBytesRange(path, offset, length)
        .map_err(|e| e.to_string())
}

fn partSizeBytes(storage: &dyn RuntimeStorageHost, partsDir: &str, partPath: &str) -> Result<u64, String> {
    // Native storage list() returns Ok(empty) for a missing directory; any Err here is a real
    // IO/permission failure that must abort rather than masquerade as 0 bytes (which would
    // cause append-mode resume to duplicate part data and fail SHA-256).
    let entries = storage.list(partsDir).map_err(|e| e.to_string())?;
    Ok(entries
        .into_iter()
        .find(|entry| entry.path == partPath && !entry.isDirectory)
        .map(|entry| entry.size.max(0) as u64)
        .unwrap_or(0))
}

struct RangePreflight {
    totalBytes: u64,
    prefix: Vec<u8>,
}

/// Sends a 1-byte ranged probe to verify real 206 + Content-Range support and exact size.
async fn preflightRangeSource(
    http: &Arc<dyn HttpHost>,
    url: &str,
    control: HttpDownloadControl,
) -> Result<Option<RangePreflight>, String> {
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 8;
    request.readTimeoutSeconds = 15;
    request
        .headers
        .push(("Accept-Encoding".into(), "identity".into()));
    request
        .headers
        .push(("Range".into(), "bytes=0-0".into()));
    let meta = Arc::new(Mutex::new((0u64, Vec::new())));
    let sink = meta.clone();
    let result = requestUpdateHttp(http.clone(), request, control, move |event| {
        let mut state = sink.lock().map_err(|e| e.to_string())?;
        match event {
            UpdateHttpEvent::Head(head) => {
                if head.statusCode != 206 {
                    return Err(format!("Range unsupported: HTTP {}", head.statusCode));
                }
                let total = head
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-range"))
                    .and_then(|(_, v)| v.rsplit('/').next())
                    .and_then(|t| t.parse::<u64>().ok())
                    .ok_or_else(|| "Missing Content-Range total on range preflight".to_string())?;
                if total == 0 {
                    return Err("Range preflight returned zero total size".into());
                }
                state.0 = total;
            }
            UpdateHttpEvent::Bytes(bytes) => {
                let need = 8usize.saturating_sub(state.1.len());
                state.1.extend_from_slice(&bytes[..bytes.len().min(need)]);
            }
        }
        Ok(())
    })
    .await;
    if let Err(error) = result {
        if error == "UPDATE_CANCELLED" {
            return Err(error);
        }
        crate::AppLogger::AppLogger::w(
            "ApplicationUpdate",
            &format!("Range preflight failed for {url}: {error}"),
        );
        return Ok(None);
    }
    let state = meta.lock().map_err(|e| e.to_string())?;
    if state.0 < PARALLEL_MIN_PACKAGE_BYTES {
        return Ok(None);
    }
    Ok(Some(RangePreflight {
        totalBytes: state.0,
        prefix: state.1.clone(),
    }))
}

/// Flushes buffered segment bytes through RuntimeStorageHost::appendBytes.
fn flushSegmentBytes(
    storage: &Arc<dyn RuntimeStorageHost>,
    partPath: &str,
    buffer: &mut Vec<u8>,
) -> Result<(), String> {
    if buffer.is_empty() {
        return Ok(());
    }
    storage
        .appendBytes(partPath, buffer)
        .map_err(|e| e.to_string())?;
    buffer.clear();
    Ok(())
}

/// Computes throughput over a slow-window sample given resumed base bytes and current part bytes.
/// `windowStartBytes` is initialized to `existing` so resumed bytes are never counted as fresh traffic.
fn segmentWindowBps(totalDoneInPart: u64, windowStartBytes: u64, elapsedMs: u64) -> u64 {
    totalDoneInPart
        .saturating_sub(windowStartBytes)
        .saturating_mul(1000)
        / elapsedMs.max(1)
}

/// Streams one byte range into a persistent part file, appending from `existing` bytes already written.
/// Returns total bytes now present in the part file on clean completion of the range request.
async fn fetchRangeChunk(
    http: &Arc<dyn HttpHost>,
    url: &str,
    storage: &Arc<dyn RuntimeStorageHost>,
    partPath: &str,
    rangeStart: u64,
    rangeEndInclusive: u64,
    existing: u64,
    segmentOffsets: &Arc<Mutex<Vec<u64>>>,
    segmentIndex: usize,
    totalBytes: u64,
    onEvent: &Arc<dyn Fn(FullUpdateProgressEvent) + Send + Sync>,
    scheduler: &Arc<dyn HostRuntimeTaskSchedulerHost>,
    control: HttpDownloadControl,
) -> Result<u64, String> {
    let expectedRemaining = rangeEndInclusive - (rangeStart + existing) + 1;
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 8;
    request.readTimeoutSeconds = 15;
    request
        .headers
        .push(("Accept-Encoding".into(), "identity".into()));
    request.headers.push((
        "Range".into(),
        format!("bytes={}-{}", rangeStart + existing, rangeEndInclusive),
    ));

    // (buffer, confirmedInPart, headSeen, windowStartMs, windowStartBytes)
    // windowStartBytes starts at `existing` because totalDoneInPart = existing + guard.1;
    // initializing at 0 would count pre-resumed bytes as fresh window throughput.
    let state = Arc::new(Mutex::new((
        Vec::<u8>::with_capacity(256 * 1024),
        0u64,
        false,
        scheduler.monotonicTimeMillis().map_err(|e| e.to_string())?,
        existing,
    )));
    let speedTrack = Arc::new(Mutex::new((scheduler.monotonicTimeMillis().map_err(|e| e.to_string())?, 0u64, 0u64)));
    let sink = state.clone();
    let flushStorage = storage.clone();
    let flushPath = partPath.to_string();
    let progressEvent = onEvent.clone();
    let clock = scheduler.clone();
    let segOffsets = segmentOffsets.clone();
    let speedLocal = speedTrack.clone();
    let segIndex = segmentIndex;

    let result = crate::UpdateHttp::requestOptional(http.clone(), request, control.clone(), move |event| {
        ensureDownloadActive(&control)?;
        match event {
            UpdateHttpEvent::Head(head) => {
                if head.statusCode != 206 {
                    return Err(format!(
                        "Range request rejected: status {} (expected 206)",
                        head.statusCode
                    ));
                }
                let contentLength = head
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.parse::<u64>().ok());
                if contentLength != Some(expectedRemaining) {
                    return Err(format!(
                        "Range Content-Length mismatch: got {:?}, expected {}",
                        contentLength, expectedRemaining
                    ));
                }
                sink.lock().map_err(|e| e.to_string())?.2 = true;
            }
            UpdateHttpEvent::Bytes(bytes) => {
                let mut guard = sink.lock().map_err(|e| e.to_string())?;
                if !guard.2 {
                    return Err("Range body delivered before headers".into());
                }
                let currentInRequest = guard.1;
                if currentInRequest + bytes.len() as u64 > expectedRemaining {
                    return Err("Range body exceeds requested range".into());
                }
                guard.0.extend_from_slice(&bytes);
                guard.1 += bytes.len() as u64;
                let totalDoneInPart = existing + guard.1;
                let now = clock.monotonicTimeMillis().map_err(|e| e.to_string())?;
                let mut needFlush = guard.0.len() >= 256 * 1024 || now.saturating_sub(guard.3) >= 2000;
                // Reconnect a segment that sustains under 128 KiB/s over a 15s window.
                if now.saturating_sub(guard.3) >= SEGMENT_SLOW_WINDOW_MS {
                    let elapsed = now.saturating_sub(guard.3).max(1);
                    let bps = segmentWindowBps(totalDoneInPart, guard.4, elapsed);
                    guard.3 = now;
                    guard.4 = totalDoneInPart;
                    needFlush = true;
                    if bps < SEGMENT_MIN_BYTES_PER_SEC {
                        drop(guard);
                        flushSegmentBytes(&flushStorage, &flushPath, &mut sink.lock().map_err(|e| e.to_string())?.0)?;
                        return Err(format!("segment trickle below {} KiB/s ({} B/s)", SEGMENT_MIN_BYTES_PER_SEC / 1024, bps));
                    }
                }
                if needFlush {
                    flushSegmentBytes(&flushStorage, &flushPath, &mut guard.0)?;
                }
                drop(guard);
                if let Ok(mut offsets) = segOffsets.lock() {
                    if segIndex < offsets.len() {
                        offsets[segIndex] = totalDoneInPart;
                    }
                    let sum: u64 = offsets.iter().sum();
                    let speedNow = if let Ok(mut track) = speedLocal.lock() {
                        let deltaBytes = totalDoneInPart.saturating_sub(track.1);
                        track.1 = totalDoneInPart;
                        if now.saturating_sub(track.0) >= 500 || track.2 == 0 {
                            let ms = now.saturating_sub(track.0).max(1);
                            track.2 = deltaBytes.saturating_mul(1000) / ms;
                            track.0 = now;
                        }
                        track.2
                    } else {
                        0
                    };
                    progressEvent(FullUpdateProgressEvent::DownloadProgress {
                        readBytes: sum.min(totalBytes),
                        totalBytes,
                        speedBytesPerSec: speedNow,
                    });
                }
            }
        }
        Ok(())
    })
    .await;
    let mut guard = state.lock().map_err(|e| e.to_string())?;
    flushSegmentBytes(storage, partPath, &mut guard.0)?;
    let flushedInRequest = guard.1;
    drop(guard);

    match result {
        Ok(true) => {
            Ok(existing + flushedInRequest)
        }
        Ok(false) => Err("Range request unexpectedly returned 404/410".into()),
        Err(error) => Err(error),
    }
}

type SegmentFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Result<usize, String>> + Send>>;

/// Runs one segment with resumable retries from its committed on-disk size.
async fn downloadSegmentWithRetries(
    http: Arc<dyn HttpHost>,
    storage: Arc<dyn RuntimeStorageHost>,
    scheduler: Arc<dyn HostRuntimeTaskSchedulerHost>,
    partsDir: String,
    partPath: String,
    url: String,
    rangeStart: u64,
    rangeEnd: u64,
    totalBytes: u64,
    segmentOffsets: Arc<Mutex<Vec<u64>>>,
    index: usize,
    onEvent: Arc<dyn Fn(FullUpdateProgressEvent) + Send + Sync>,
    control: HttpDownloadControl,
) -> Result<usize, String> {
    let expectedLen = rangeEnd - rangeStart + 1;
    let mut lastError = String::from("segment incomplete");
    for attempt in 0..=SEGMENT_MAX_RETRIES {
        ensureDownloadActive(&control)?;
        let onDisk = partSizeBytes(storage.as_ref(), &partsDir, &partPath)?.min(expectedLen);
        if onDisk >= expectedLen {
                if let Ok(mut offsets) = segmentOffsets.lock() {
                offsets[index] = expectedLen;
            }
            return Ok(index);
        }
        match fetchRangeChunk(
            &http,
            &url,
            &storage,
            &partPath,
            rangeStart,
            rangeEnd,
            onDisk,
            &segmentOffsets,
            index,
            totalBytes,
            &onEvent,
            &scheduler,
            control.clone(),
        )
        .await
        {
            Ok(done) if done >= expectedLen => {
                if let Ok(mut offsets) = segmentOffsets.lock() {
                    offsets[index] = expectedLen;
                }
                return Ok(index);
            }
            Ok(done) => {
                lastError = format!("segment {index} stream closed early at {done}/{expectedLen}");
            }
            Err(error) => {
                if error == "UPDATE_CANCELLED" || control.isCancelled() {
                    return Err("UPDATE_CANCELLED".into());
                }
                lastError = error;
            }
        }
        // Reconcile shared progress with durable bytes on disk so a retry never double-counts.
        let durable = partSizeBytes(storage.as_ref(), &partsDir, &partPath)?.min(expectedLen);
        if let Ok(mut offsets) = segmentOffsets.lock() {
            offsets[index] = durable;
        }
        crate::AppLogger::AppLogger::w(
            "ApplicationUpdate",
            &format!(
                "Segment {} resume attempt {}/{} from {} bytes: {}",
                index, attempt + 1, SEGMENT_MAX_RETRIES, durable, lastError
            ),
        );
        if attempt >= SEGMENT_MAX_RETRIES {
            break;
        }
    }
    Err(lastError)
}

/// Downloads a range-capable package across parallel segments with resume, then merges and hashes atomically.
async fn downloadParallelFromSource<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    expectedHash: Option<&str>,
    onEvent: F,
) -> Result<bool, String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    use futures_util::{stream::FuturesUnordered, StreamExt};

    let http = context
        .httpHost
        .as_ref()
        .ok_or("HttpHost is required for updates")?
        .clone();
    let storage = context
        .runtimeStorageHost
        .as_ref()
        .ok_or("RuntimeStorageHost is required for parallel updates")?
        .clone();
    let scheduler = context
        .hostRuntimeTaskSchedulerHost
        .as_ref()
        .ok_or("Host clock is required for updates")?
        .clone();
    let writes = context
        .runtimeStorageWriteHost
        .as_ref()
        .ok_or("RuntimeStorageWriteHost is required for updates")?
        .clone();

    let Some(preflight) = preflightRangeSource(&http, url, control.clone()).await? else {
        return Ok(false);
    };
    let total = preflight.totalBytes;
    if total < PARALLEL_MIN_PACKAGE_BYTES {
        return Ok(false);
    }
    let mut segmentCount = ((total + PARALLEL_TARGET_PART_BYTES - 1) / PARALLEL_TARGET_PART_BYTES) as usize;
    segmentCount = segmentCount.clamp(2, PARALLEL_MAX_SEGMENTS);
    while segmentCount > 1 && (total / segmentCount as u64) < PARALLEL_MIN_PART_BYTES {
        segmentCount -= 1;
    }
    if segmentCount < 2 {
        return Ok(false);
    }
    let partSize = (total + segmentCount as u64 - 1) / segmentCount as u64;
    let ranges: Vec<(u64, u64)> = (0..segmentCount)
        .map(|i| {
            let start = (i as u64) * partSize;
            let end = (start + partSize).min(total).saturating_sub(1);
            (start, end)
        })
        .filter(|(start, end)| start <= end)
        .collect();
    let actualSegments = ranges.len();
    if actualSegments < 2 {
        return Ok(false);
    }

    cleanupParallelParts(context, out);
    struct PartsGuard {
        storage: Arc<dyn RuntimeStorageHost>,
        dir: String,
        keep: bool,
    }
    impl Drop for PartsGuard {
        fn drop(&mut self) {
            if !self.keep {
                let _ = self.storage.delete(&self.dir, true);
            }
        }
    }
    let mut partsGuard = PartsGuard {
        storage: storage.clone(),
        dir: format!("{out}.parts"),
        keep: false,
    };
    let partsDir = partsGuard.dir.clone();
    crate::AppLogger::AppLogger::i(
        "ApplicationUpdate",
        &format!(
            "Parallel download: {} range segments over {} bytes",
            actualSegments, total
        ),
    );

    let segmentOffsets = Arc::new(Mutex::new(vec![0u64; actualSegments]));
    let onEventArc: Arc<dyn Fn(FullUpdateProgressEvent) + Send + Sync> = Arc::new(onEvent);
    let mut nextSegment = 0usize;
    let mut active: FuturesUnordered<SegmentFuture> = FuturesUnordered::new();
    let mut completed = vec![false; actualSegments];

    let launchNext = |next: &mut usize,
                      futures: &mut FuturesUnordered<SegmentFuture>|
     -> bool {
        if *next >= ranges.len() {
            return false;
        }
        let index = *next;
        *next += 1;
        let (rangeStart, rangeEnd) = ranges[index];
        let future = downloadSegmentWithRetries(
            http.clone(),
            storage.clone(),
            scheduler.clone(),
            partsDir.clone(),
            format!("{partsDir}/part-{index}"),
            url.to_string(),
            rangeStart,
            rangeEnd,
            total,
            segmentOffsets.clone(),
            index,
            onEventArc.clone(),
            control.clone(),
        );
        futures.push(Box::pin(future));
        true
    };

    for _ in 0..actualSegments {
        if !launchNext(&mut nextSegment, &mut active) {
            break;
        }
    }

    let mut firstError: Option<String> = None;
    while let Some(result) = active.next().await {
        ensureDownloadActive(&control)?;
        match result {
            Ok(index) => completed[index] = true,
            Err(error) => {
                if error == "UPDATE_CANCELLED" || control.isCancelled() {
                    drop(active);
                    cleanupParallelParts(context, out);
                    return Err("UPDATE_CANCELLED".into());
                }
                if firstError.is_none() {
                    firstError = Some(error);
                }
            }
        }
        launchNext(&mut nextSegment, &mut active);
    }
    ensureDownloadActive(&control)?;
    if !completed.iter().all(|done| *done) {
        cleanupParallelParts(context, out);
        return Err(firstError.unwrap_or_else(|| "Parallel update segments incomplete".into()));
    }

    // Merge parts in order through the atomic write session while computing SHA-256.
    let mut session = writes
        .createWriteSession(out)
        .map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut prefixBuf: Vec<u8> = Vec::with_capacity(8);
    let mut merged = 0u64;
    for index in 0..actualSegments {
        let partPath = format!("{partsDir}/part-{index}");
        let size = partSizeBytes(storage.as_ref(), &partsDir, &partPath)?;
        let mut offset = 0u64;
        while offset < size {
            let want = (size - offset).min(512 * 1024) as usize;
            let bytes = readPartSlice(storage.as_ref(), &partPath, offset, want)?;
            if bytes.is_empty() {
                cleanupParallelParts(context, out);
                return Err(format!("Unexpected EOF in segment {partPath}"));
            }
            session.writeChunk(&bytes).map_err(|e| e.to_string())?;
            hasher.update(&bytes);
            if prefixBuf.len() < 8 {
                let need = 8 - prefixBuf.len();
                prefixBuf.extend_from_slice(&bytes[..bytes.len().min(need)]);
            }
            offset += bytes.len() as u64;
            merged += bytes.len() as u64;
        }
    }
    if merged != total {
        cleanupParallelParts(context, out);
        return Err(format!("Parallel merged size {merged} != {total}"));
    }
    validateDownloadedUpdatePackage(&prefixBuf, name)?;
    if let Some(expected) = expectedHash {
        let digest = format!("{:x}", hasher.finalize());
        if digest != expected {
            cleanupParallelParts(context, out);
            return Err(format!(
                "UPDATE_INTEGRITY: parallel download SHA-256 mismatch ({digest} != {expected})"
            ));
        }
    }
    session.commit().map_err(|e| e.to_string())?;
    cleanupParallelParts(context, out);
    partsGuard.keep = true;
    crate::AppLogger::AppLogger::i(
        "ApplicationUpdate",
        &format!("Parallel download verified and merged {} bytes", total),
    );
    Ok(true)
}

/// Streams one resource transactionally and commits only a complete response.
async fn downloadPackageFromSource<F>(
    url: &str,
    out: &str,
    name: &str,
    context: &HostManager,
    control: HttpDownloadControl,
    optional: bool,
    expectedHash: Option<&str>,
    onEvent: F,
) -> Result<bool, String>
where
    F: Fn(FullUpdateProgressEvent) + Send + Sync + 'static,
{
    let writes = context
        .runtimeStorageWriteHost
        .as_ref()
        .ok_or("RuntimeStorageWriteHost is required for updates")?;
    let http = context
        .httpHost
        .clone()
        .ok_or("HttpHost is required for updates")?;
    let scheduler = context
        .hostRuntimeTaskSchedulerHost
        .clone()
        .ok_or("Host clock is required for updates")?;
    let state = Arc::new(Mutex::new(StagedUpdate {
        writer: Some(
            writes
                .createWriteSession(out)
                .map_err(|error| error.to_string())?,
        ),
        prefix: Vec::with_capacity(8),
        received: 0,
        total: 0,
        hash: Sha256::new(),
    }));
    let progressState = Arc::new(Mutex::new(DownloadThroughputWindow {
        windowStartMs: scheduler
            .monotonicTimeMillis()
            .map_err(|error| error.to_string())?,
        windowStartBytes: 0,
    }));

    let progressWindow = progressState.clone();
    let sink = state.clone();
    let mut lastTime = scheduler
        .monotonicTimeMillis()
        .map_err(|error| error.to_string())?;
    let active = control.clone();
    let consume = move |event| {
        ensureDownloadActive(&active)?;
        let mut state = sink.lock().map_err(|error| error.to_string())?;
        match event {
            UpdateHttpEvent::Head(head) => {
                state.total = head
                    .headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .ok_or("Update response has no Content-Length")?
                    .1
                    .parse::<u64>()
                    .map_err(|error| error.to_string())?;
                if state.total == 0 {
                    return Err("Update package Content-Length must be positive".into());
                }
            }
            UpdateHttpEvent::Bytes(bytes) => {
                let next = state
                    .received
                    .checked_add(bytes.len() as u64)
                    .ok_or("Update byte count overflow")?;
                if next > state.total {
                    return Err("Update package exceeds Content-Length".into());
                }
                state
                    .writer
                    .as_mut()
                    .expect("active update session")
                    .writeChunk(&bytes)
                    .map_err(|error| error.to_string())?;
                state.hash.update(&bytes);
                let prefixBytes = bytes.len().min(8 - state.prefix.len());
                state.prefix.extend_from_slice(&bytes[..prefixBytes]);
                let now = scheduler
                    .monotonicTimeMillis()
                    .map_err(|error| error.to_string())?;
                let speed = (next - state.received).saturating_mul(1000)
                    / now.saturating_sub(lastTime).max(1);
                lastTime = now;
                state.received = next;
                let event = FullUpdateProgressEvent::DownloadProgress {
                    readBytes: state.received,
                    totalBytes: state.total,
                    speedBytesPerSec: speed,
                };
                let currentReceived = state.received;
                drop(state);
                if let Ok(mut window) = progressWindow.lock() {
                    if isDownloadWindowTooSlow(&mut window, now, currentReceived) {
                        return Err(format!(
                            "Download source too slow (below {} KiB/s over {}s)",
                            MIN_DOWNLOAD_BYTES_PER_SEC / 1024,
                            DOWNLOAD_WINDOW_MS / 1000,
                        ));
                    }
                }
                onEvent(event);
            }
        }
        Ok(())
    };
    let mut request = updateHttpRequest(url, "GET");
    request.connectTimeoutSeconds = 8;
    request.readTimeoutSeconds = 15;
    request
        .headers
        .push(("Accept-Encoding".into(), "identity".into()));
    let present = if optional {
        crate::UpdateHttp::requestOptional(http, request, control.clone(), consume).await?
    } else {
        requestUpdateHttp(http, request, control.clone(), consume).await?;
        true
    };
    ensureDownloadActive(&control)?;
    if !present {
        return Ok(false);
    }
    let mut state = state.lock().map_err(|error| error.to_string())?;
    if state.received != state.total || state.total == 0 {
        return Err("Update package is incomplete".into());
    }
    validateDownloadedUpdatePackage(&state.prefix, name)?;
    if let Some(expectedHash) = expectedHash {
        if format!("{:x}", state.hash.clone().finalize()) != expectedHash {
            return Err("UPDATE_INTEGRITY: downloaded update SHA-256 mismatch".into());
        }
    }
    state
        .writer
        .take()
        .expect("active update session")
        .commit()
        .map_err(|error| error.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use operit_host_api::{HttpRequestData, HttpDownloadControl};
    use super::{
        selectLatestReleaseInfo, selectLatestReleaseInfoFromPages, FullUpdateChannel,
        FullUpdateTarget, GitHubRelease, GitHubReleaseAsset, GithubReleaseUtil,
        GITHUB_RELEASE_PAGE_SIZE,
    };

    #[test]
    fn shared_update_source_validation_rejects_foreign_or_traversing_assets() {
        let name = "operit2-app-linux-x86_64-2.0.0.tar.gz";
        assert!(super::validateUpdatePackageSource(
            &format!("https://github.com/AvaEthan/nainazi/releases/download/v2.0.0/{name}"),
            name
        )
        .is_ok());
        assert!(super::validateUpdatePackageSource(
            &format!("https://github.com/AvaEthan/nainazi/releases/download/v2.0.0/{name}.update.json"),
            &format!("{name}.update.json")
        ).is_ok());
        assert!(super::validateUpdatePackageSource(
            &format!("https://github.com/other/Operit2-nightly/releases/download/v2.0.0/{name}"),
            name
        )
        .is_err());
        assert!(super::validateUpdatePackageSource("https://evil.example/install", name).is_err());
        assert!(super::validateUpdatePackageSource(
            "https://github.com/AvaEthan/nainazi/releases/download/v2/a",
            "../a"
        )
        .is_err());
        assert!(super::validateUpdatePackageSource(
            "https://github.com/AvaEthan/nainazi/releases/download/v2/wrong",
            name
        )
        .is_err());
    }
    #[test]
    fn shared_package_validation_rejects_html_and_accepts_native_headers() {
        for (name, header) in [
            ("app.pkg", &b"xar!"[..]),
            ("cli.tar.gz", &b"\x1f\x8bxx"[..]),
            ("app.apk", &b"PK\x03\x04"[..]),
            ("app.msi", &b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"[..]),
        ] {
            assert!(super::validateDownloadedUpdatePackage(b"<html>error</html>", name).is_err());
            assert!(super::validateDownloadedUpdatePackage(b"", name).is_err());
            super::validateDownloadedUpdatePackage(header, name).unwrap();
        }
    }

    #[test]
    fn macos_installer_matches_distribution_and_channel() {
        for buildType in ["sandbox", "unsandbox"] {
            let target = FullUpdateTarget::app("macos", "aarch64")
                .unwrap()
                .withMacosInstaller(buildType)
                .unwrap();
            assert_eq!(
                target.assetNameForVersion("v2.0.0-preview.35").unwrap(),
                format!("operit2-app-macos-universal-{buildType}-2.0.0-preview.35.pkg")
            );
            let other = FullUpdateTarget::app("macos", "aarch64")
                .unwrap()
                .withMacosInstaller(if buildType == "sandbox" {
                    "unsandbox"
                } else {
                    "sandbox"
                })
                .unwrap();
            let releases = vec![
                release_for_target("2.0.0-preview.36", &other),
                release_for_target("2.0.0-preview.35", &target),
            ];
            let selected =
                selectLatestReleaseInfo(releases.clone(), &target, FullUpdateChannel::Preview)
                    .unwrap()
                    .unwrap();
            assert_eq!(selected.version, "2.0.0-preview.35");
            assert!(
                selectLatestReleaseInfo(releases, &target, FullUpdateChannel::Stable)
                    .unwrap()
                    .is_none()
            );
        }
        assert!(FullUpdateTarget::new("cli", "linux", "x86_64")
            .unwrap()
            .withMacosInstaller("sandbox")
            .is_err());
        assert!(FullUpdateTarget::app("macos", "aarch64")
            .unwrap()
            .withMacosInstaller("other")
            .is_err());
    }

    /// Builds a release containing one exact platform package for discovery tests.
    fn release_for_target(version: &str, target: &FullUpdateTarget) -> GitHubRelease {
        GitHubRelease {
            tag_name: format!("v{version}"),
            body: None,
            html_url: format!("https://example.com/releases/v{version}"),
            draft: false,
            prerelease: !super::parseVersion(version)
                .unwrap()
                .prerelease
                .identifiers
                .is_empty(),
            assets: vec![GitHubReleaseAsset {
                digest: None,
                name: target.assetNameForVersion(version).unwrap(),
                browser_download_url: "https://example.com/update".to_string(),
            }],
        }
    }

    /// Keeps MSI-managed apps on MSI assets even when a newer ZIP release exists.
    #[test]
    fn windows_installation_identity_selects_the_exact_package_format() {
        use operit_host_api::{ApplicationUpdatePackage, ApplicationUpdateTarget};
        let msi = FullUpdateTarget::fromApplicationTarget(ApplicationUpdateTarget {
            installTiming: operit_host_api::AppInstallTiming::Immediate,
            arch: "x86_64".into(),
            package: ApplicationUpdatePackage::WindowsMsi,
        })
        .unwrap();
        let zip = FullUpdateTarget::fromApplicationTarget(ApplicationUpdateTarget {
            installTiming: operit_host_api::AppInstallTiming::Immediate,
            arch: "x86_64".into(),
            package: ApplicationUpdatePackage::WindowsZip,
        })
        .unwrap();
        let releases = vec![
            release_for_target("2.0.0-preview.32", &zip),
            release_for_target("2.0.0-preview.31", &msi),
        ];
        let selected = selectLatestReleaseInfo(releases.clone(), &msi, FullUpdateChannel::Preview)
            .unwrap()
            .unwrap();
        assert_eq!(
            selected.assetName,
            "operit2-app-windows-x86_64-2.0.0-preview.31.msi"
        );
        assert_eq!(
            selectLatestReleaseInfo(releases, &zip, FullUpdateChannel::Preview)
                .unwrap()
                .unwrap()
                .version,
            "2.0.0-preview.32"
        );
        assert!(selectLatestReleaseInfo(
            vec![release_for_target("2.0.0-preview.32", &zip)],
            &msi,
            FullUpdateChannel::Preview
        )
        .unwrap()
        .is_none());
        assert!(
            FullUpdateTarget::fromApplicationTarget(ApplicationUpdateTarget {
                installTiming: operit_host_api::AppInstallTiming::Immediate,
                arch: "aarch64".into(),
                package: ApplicationUpdatePackage::WindowsMsi,
            })
            .is_err()
        );
    }

    /// Finds a compatible older release beyond a full page of other architectures.
    #[tokio::test]
    async fn finds_older_target_package_on_next_page() {
        let target = FullUpdateTarget::new("app", "windows", "aarch64").unwrap();
        let other = FullUpdateTarget::new("app", "windows", "x86_64").unwrap();
        let mut requested_pages = Vec::new();
        let selected =
            selectLatestReleaseInfoFromPages(&target, FullUpdateChannel::Preview, |page| {
                std::future::ready({
                    requested_pages.push(page);
                    match page {
                        1 => Ok(vec![
                            release_for_target("2.0.0-preview.30", &other);
                            GITHUB_RELEASE_PAGE_SIZE
                        ]),
                        2 => Ok(vec![release_for_target("2.0.0-preview.20", &target)]),
                        _ => panic!("unexpected release page {page}"),
                    }
                })
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(requested_pages, vec![1, 2]);
        assert_eq!(selected.version, "2.0.0-preview.20");
        assert_eq!(
            selected.assetName,
            target.assetNameForVersion(&selected.version).unwrap()
        );
        assert!(
            GithubReleaseUtil::compareVersions(&selected.version, "2.0.0-preview.19").unwrap() > 0
        );
        assert!(
            GithubReleaseUtil::compareVersions(&selected.version, "2.0.0-preview.21").unwrap() < 0
        );
    }

    /// Stops after the first matching page even when that page is full.
    #[tokio::test]
    async fn stops_loading_pages_when_target_package_is_found() {
        let target = FullUpdateTarget::new("cli", "linux", "aarch64").unwrap();
        let selected =
            selectLatestReleaseInfoFromPages(&target, FullUpdateChannel::Preview, |page| {
                std::future::ready({
                    assert_eq!(page, 1, "older pages must not be fetched after a match");
                    let mut releases = vec![
                        release_for_target("2.0.0-preview.9", &target);
                        GITHUB_RELEASE_PAGE_SIZE
                    ];
                    releases[1] = release_for_target("2.0.0-preview.16", &target);
                    Ok(releases)
                })
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(selected.version, "2.0.0-preview.16");
    }

    /// Loads older pages only when the installed channel rejects the current page.
    #[tokio::test]
    async fn loads_older_pages_only_for_compatible_channel() {
        let target = FullUpdateTarget::new("cli", "linux", "aarch64").unwrap();
        for (channel, expected, expected_pages) in [
            (FullUpdateChannel::Preview, "2.1.0-preview.1", vec![1]),
            (FullUpdateChannel::Stable, "2.0.1", vec![1, 2]),
        ] {
            let mut requested_pages = Vec::new();
            let selected = selectLatestReleaseInfoFromPages(&target, channel, |page| {
                std::future::ready({
                    requested_pages.push(page);
                    match page {
                        1 => Ok(vec![
                            release_for_target("2.1.0-preview.1", &target);
                            GITHUB_RELEASE_PAGE_SIZE
                        ]),
                        2 => Ok(vec![release_for_target("2.0.1", &target)]),
                        _ => panic!("unexpected release page {page}"),
                    }
                })
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(selected.version, expected);
            assert_eq!(requested_pages, expected_pages);
        }
    }

    /// Exhausts a full final page before reporting that no compatible package exists.
    #[tokio::test]
    async fn returns_no_package_after_exhausting_pages() {
        let target = FullUpdateTarget::new("app", "windows", "aarch64").unwrap();
        let other = FullUpdateTarget::new("cli", "windows", "aarch64").unwrap();
        let mut requested_pages = Vec::new();
        let selected =
            selectLatestReleaseInfoFromPages(&target, FullUpdateChannel::Preview, |page| {
                std::future::ready({
                    requested_pages.push(page);
                    match page {
                        1 => Ok(vec![
                            release_for_target("2.0.0", &other);
                            GITHUB_RELEASE_PAGE_SIZE
                        ]),
                        2 => Ok(Vec::new()),
                        _ => panic!("unexpected release page {page}"),
                    }
                })
            })
            .await
            .unwrap();
        assert_eq!(requested_pages, vec![1, 2]);
        assert!(selected.is_none());
    }

    /// Reports a network error encountered while loading a required older page.
    #[tokio::test]
    async fn propagates_later_page_errors() {
        let target = FullUpdateTarget::new("cli", "windows", "x86_64").unwrap();
        let other = FullUpdateTarget::new("cli", "windows", "aarch64").unwrap();
        let error = selectLatestReleaseInfoFromPages(&target, FullUpdateChannel::Preview, |page| {
            std::future::ready(match page {
                1 => Ok(vec![
                    release_for_target("2.0.0", &other);
                    GITHUB_RELEASE_PAGE_SIZE
                ]),
                2 => Err("HTTP 403".to_string()),
                _ => panic!("unexpected release page {page}"),
            })
        })
        .await
        .unwrap_err();
        assert_eq!(error, "HTTP 403");
    }

    /// Builds installed-version CLI names for the supported desktop targets.
    #[test]
    fn builds_cli_asset_names_from_release_spec() {
        let windows = FullUpdateTarget::new("cli", "windows", "x86_64").unwrap();
        assert_eq!(
            windows.assetName().unwrap(),
            format!(
                "operit2-cli-windows-x86_64-{}.zip",
                env!("CARGO_PKG_VERSION")
            )
        );

        let linux = FullUpdateTarget::new("cli", "linux", "aarch64").unwrap();
        assert_eq!(
            linux.assetName().unwrap(),
            format!(
                "operit2-cli-linux-aarch64-{}.tar.gz",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    /// Builds installed-version App names with the packaged platform architecture.
    #[test]
    fn builds_app_asset_names_from_release_spec() {
        let android = FullUpdateTarget::new("app", "android", "arm64-v8a").unwrap();
        assert_eq!(
            android.assetName().unwrap(),
            format!(
                "operit2-app-android-arm64-v8a-{}.apk",
                env!("CARGO_PKG_VERSION")
            )
        );

        let macos = FullUpdateTarget::new("app", "macos", "x86_64").unwrap();
        assert_eq!(
            macos.assetName().unwrap(),
            format!(
                "operit2-app-macos-universal-{}.zip",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[test]
    fn rejects_unsupported_targets() {
        assert!(FullUpdateTarget::new("cli", "android", "arm64-v8a").is_err());
        assert!(FullUpdateTarget::new("app", "windows", "x86").is_err());
    }

    /// Selects a release by its own version and exact product target.
    #[test]
    fn selects_release_by_exact_target_asset() {
        let releases = vec![GitHubRelease {
            tag_name: "v2.0.0-preview.1".to_string(),
            body: Some("CLI preview".to_string()),
            html_url: "https://github.com/AvaEthan/nainazi/releases/tag/v2.0.0-preview.1"
                .to_string(),
            draft: false,
            prerelease: true,
            assets: vec![GitHubReleaseAsset {
                digest: None,
                name: "operit2-cli-windows-x86_64-2.0.0-preview.1.zip".to_string(),
                browser_download_url:
                    "https://github.com/AvaEthan/nainazi/releases/download/v2.0.0-preview.1/operit2-cli-windows-x86_64-2.0.0-preview.1.zip"
                        .to_string(),
            }],
        }];

        let cli = selectLatestReleaseInfo(
            releases.clone(),
            &FullUpdateTarget::new("cli", "windows", "x86_64").unwrap(),
            FullUpdateChannel::Preview,
        )
        .unwrap();
        assert_eq!(cli.unwrap().version, "2.0.0-preview.1");

        let app = selectLatestReleaseInfo(
            releases,
            &FullUpdateTarget::new("app", "windows", "x86_64").unwrap(),
            FullUpdateChannel::Preview,
        )
        .unwrap();
        assert!(app.is_none());
    }

    /// Matches full versions, products, and architectures for every packaged platform.
    #[test]
    fn selects_all_platforms_by_exact_versioned_asset() {
        let targets = [
            ("app", "windows", "x86_64", "x86_64", "zip"),
            ("app", "windows", "aarch64", "aarch64", "zip"),
            ("app", "linux", "x86_64", "x86_64", "tar.gz"),
            ("app", "linux", "aarch64", "aarch64", "tar.gz"),
            ("app", "macos", "x86_64", "universal", "zip"),
            ("app", "macos", "aarch64", "universal", "zip"),
            ("app", "macos", "universal", "universal", "zip"),
            ("app", "android", "arm64-v8a", "arm64-v8a", "apk"),
            ("app", "android", "armeabi-v7a", "armeabi-v7a", "apk"),
            ("app", "android", "x86_64", "x86_64", "apk"),
            ("app", "ios", "arm64", "arm64", "zip"),
            ("app", "ohos", "arm64", "arm64", "hap"),
            ("cli", "windows", "x86_64", "x86_64", "zip"),
            ("cli", "windows", "aarch64", "aarch64", "zip"),
            ("cli", "linux", "x86_64", "x86_64", "tar.gz"),
            ("cli", "linux", "aarch64", "aarch64", "tar.gz"),
            ("cli", "macos", "x86_64", "x86_64", "tar.gz"),
            ("cli", "macos", "aarch64", "aarch64", "tar.gz"),
        ];
        for (product, platform, arch, packagedArch, extension) in targets {
            let target = FullUpdateTarget::new(product, platform, arch).unwrap();
            for version in ["2.0.0-preview.16", "2.0.0"] {
                let stem = format!("operit2-{product}-{platform}-{packagedArch}");
                let expected = format!("{stem}-{version}.{extension}");
                assert_eq!(target.assetNameForVersion(version).unwrap(), expected);
                for (name, accepted) in [
                    (expected.clone(), true),
                    (format!("{expected}.sig"), false),
                    (format!("{stem}-1.9.0.{extension}"), false),
                    (format!("{stem}.{extension}"), false),
                    (
                        format!("operit2-other-{platform}-{packagedArch}-{version}.{extension}"),
                        false,
                    ),
                ] {
                    let release = GitHubRelease {
                        tag_name: format!("v{version}"),
                        body: None,
                        html_url: "https://example.com/release".to_string(),
                        draft: false,
                        prerelease: version == "2.0.0-preview.16",
                        assets: vec![GitHubReleaseAsset {
                            digest: None,
                            name,
                            browser_download_url: "https://example.com/update".to_string(),
                        }],
                    };
                    let selected =
                        selectLatestReleaseInfo(vec![release], &target, FullUpdateChannel::Preview)
                            .unwrap();
                    assert_eq!(selected.is_some(), accepted, "{expected}");
                    if let Some(info) = selected {
                        assert_eq!(info.assetName, expected);
                        assert_eq!(info.version, version);
                    }
                }
            }
        }
    }

    /// Orders matching packages by release SemVer rather than lexical filenames.
    #[test]
    fn selects_newest_versioned_package_for_channel() {
        let target = FullUpdateTarget::new("cli", "linux", "aarch64").unwrap();
        let releases = ["2.0.0-preview.9", "2.0.0-preview.16", "2.0.0"]
            .into_iter()
            .map(|version| GitHubRelease {
                tag_name: format!("v{version}"),
                body: None,
                html_url: "https://example.com/release".to_string(),
                draft: false,
                prerelease: version != "2.0.0",
                assets: vec![GitHubReleaseAsset {
                    digest: None,
                    name: target.assetNameForVersion(version).unwrap(),
                    browser_download_url: "https://example.com/update".to_string(),
                }],
            })
            .collect::<Vec<_>>();
        for channel in [FullUpdateChannel::Preview, FullUpdateChannel::Stable] {
            let selected = selectLatestReleaseInfo(releases.clone(), &target, channel)
                .unwrap()
                .unwrap();
            assert_eq!(selected.version, "2.0.0");
        }
        let selected =
            selectLatestReleaseInfo(releases[..2].to_vec(), &target, FullUpdateChannel::Preview)
                .unwrap()
                .unwrap();
        assert_eq!(selected.version, "2.0.0-preview.16");
    }

    #[test]
    fn compares_release_tags_with_build_number() {
        assert_eq!(
            GithubReleaseUtil::compareVersions(
                "v2.0.0+20260619.shaabcdef",
                "2.0.0+20260618.sha123456"
            )
            .unwrap(),
            0
        );
        assert!(GithubReleaseUtil::compareVersions("v2.0.1-dev.1", "2.0.0").unwrap() > 0);
    }

    #[test]
    fn compares_release_tags_with_prerelease_order() {
        assert!(
            GithubReleaseUtil::compareVersions("v2.0.0-preview.2", "2.0.0-preview.1").unwrap() > 0
        );
        assert!(GithubReleaseUtil::compareVersions("v2.0.0-rc.1", "2.0.0-preview.9").unwrap() > 0);
        assert!(GithubReleaseUtil::compareVersions("v2.0.0", "2.0.0-rc.9").unwrap() > 0);
        assert!(
            GithubReleaseUtil::compareVersions("v2.0.0-dev.20260619", "2.0.0-preview.1").unwrap()
                < 0
        );
    }

    #[test]
    fn rejects_invalid_release_tags() {
        assert!(GithubReleaseUtil::compareVersions("2.0", "2.0.0").is_err());
        assert!(GithubReleaseUtil::compareVersions("2.0.0-preview..1", "2.0.0").is_err());
        assert!(GithubReleaseUtil::compareVersions("2.0.0+build+extra", "2.0.0").is_err());
    }

    #[test]
    fn parses_per_run_build_tags_and_orders_them_above_the_base_version() {
        // Fork CI publishes per-run tags; semver allows '-' inside prerelease
        // identifiers, so both the legacy '-b' and the staged '.b' forms parse.
        let legacy = super::parseVersion("2.0.0-rc.2-b2087.12").unwrap();
        assert_eq!((legacy.major, legacy.minor, legacy.patch), (2, 0, 0));
        assert_eq!(legacy.prerelease.identifiers.len(), 3);
        super::parseVersion("v2.0.0-rc.2.b2087.13").unwrap();
        super::parseVersion("2.0.0-b2087.13").unwrap();
        assert!(
            GithubReleaseUtil::compareVersions("v2.0.0-rc.2-b2087.12", "2.0.0-rc.2").unwrap() > 0
        );
        assert!(
            GithubReleaseUtil::compareVersions("v2.0.0-rc.2.b2087.13", "2.0.0-rc.2").unwrap() > 0
        );
        assert!(
            GithubReleaseUtil::compareVersions("v2.0.0-rc.2.b2087.13", "2.0.0-rc.2.b2087.12")
                .unwrap()
                > 0
        );
    }

    #[test]
    fn skips_unparseable_or_mismatched_releases_instead_of_failing_the_scan() {
        let target = FullUpdateTarget::app("android", "arm64-v8a").unwrap();
        let mut unparseable = release_for_target("2.0.0-rc.2", &target);
        unparseable.tag_name = "not-a-version".to_string();
        let mut mismatched = release_for_target("2.0.0-rc.2.b2087.14", &target);
        mismatched.prerelease = false;
        let good = release_for_target("2.0.0-rc.2.b2087.13", &target);
        let selected = selectLatestReleaseInfo(
            vec![unparseable, mismatched, good],
            &target,
            FullUpdateChannel::Preview,
        )
        .unwrap()
        .unwrap();
        assert_eq!(selected.version, "2.0.0-rc.2.b2087.13");
    }

    // --- Metadata discovery without api.github.com rate-limit dependence ---

    struct DiscoveryHttpFixture {
        bodies: std::collections::BTreeMap<String, Vec<u8>>,
        requests: Mutex<Vec<String>>,
    }

    impl operit_host_api::HttpStreamHost for DiscoveryHttpFixture {
        fn openHttpByteStream(
            &self,
            _: String,
            _: HttpRequestData,
            _: operit_host_api::HttpStreamOpenedCallback,
            _: operit_host_api::HttpStreamChunkCallback,
            _: operit_host_api::HttpStreamClosedCallback,
        ) -> operit_host_api::HostResult<()> {
            panic!("response headers required")
        }
        fn openHttpResponseStream(
            &self,
            _: String,
            request: HttpRequestData,
            head: operit_host_api::HttpStreamResponseCallback,
            bytes: operit_host_api::HttpStreamChunkCallback,
            closed: operit_host_api::HttpStreamClosedCallback,
        ) -> operit_host_api::HostResult<()> {
            self.requests.lock().unwrap().push(request.url.clone());
            let base_url = request.url.split('?').next().unwrap_or(&request.url);
            let body = self.bodies.get(&request.url).or_else(|| self.bodies.get(base_url));
            if body.is_none() {
                head(operit_host_api::HttpResponseHead {
                    finalUrl: request.url.clone(),
                    statusCode: 403,
                    statusMessage: "Forbidden".into(),
                    headers: vec![],
                });
                closed(Ok(()));
                return Ok(());
            }
            let body = body.unwrap();
            head(operit_host_api::HttpResponseHead {
                finalUrl: request.url,
                statusCode: 200,
                statusMessage: "OK".into(),
                headers: vec![("Content-Length".into(), body.len().to_string())],
            });
            bytes(body.clone());
            closed(Ok(()));
            Ok(())
        }
        fn closeHttpByteStream(&self, _: &str) -> operit_host_api::HostResult<()> { Ok(()) }
    }

    #[operit_host_api::async_trait]
    impl operit_host_api::HttpHost for DiscoveryHttpFixture {
        fn imageDelivery(&self) -> operit_host_api::HttpImageDelivery {
            operit_host_api::HttpImageDelivery::Bytes
        }
        async fn executeHttpRequest(
            &self,
            _: HttpRequestData,
        ) -> operit_host_api::HostResult<operit_host_api::HttpResponseData> {
            panic!("stream http required")
        }
        fn downloadFiles(
            &self,
            _: operit_host_api::HttpDownloadRequest,
            _: HttpDownloadControl,
            _: operit_host_api::HttpDownloadProgressCallback,
        ) -> operit_host_api::HostResult<operit_host_api::HttpDownloadResult> {
            panic!("stream http required")
        }
    }

    fn pointerReleaseJson(tag: &str, prerelease: bool) -> serde_json::Value {
        let ver = tag.trim_start_matches('v');
        let asset = format!("operit2-app-android-arm64-v8a-{ver}.apk");
        let manifest = format!("{asset}.update.json");
        let base = format!("https://github.com/AvaEthan/nainazi/releases/download/{tag}");
        serde_json::json!({
            "tag_name": tag,
            "body": "notes for pointer",
            "html_url": format!("https://github.com/AvaEthan/nainazi/releases/tag/{tag}"),
            "draft": false,
            "prerelease": prerelease,
            "assets": [
                {"name": asset, "browser_download_url": format!("{base}/{asset}"), "digest": "sha256:abc"},
                {"name": manifest, "browser_download_url": format!("{base}/{manifest}"), "digest": "sha256:def"}
            ]
        })
    }

    #[test]
    fn discovery_sources_prefer_static_pointer_via_mirrors_and_never_start_with_direct_api() {
        let sources = super::metadataDiscoverySources(
            FullUpdateChannel::Preview,
            "https://api.github.com/repos/AvaEthan/nainazi/releases?page=1&per_page=30",
            true,
        );
        assert!(!sources.is_empty());
        let expected_pointer = String::from("https://github.com/AvaEthan/nainazi/releases/download/") + super::UPDATE_POINTER_TAG + "/" + super::UPDATE_POINTER_ASSET;
        assert!(!sources[0].contains("api.github.com"), "first source must not hit rate-limited API: {}", sources[0]);
        assert!(sources.iter().any(|u| u.contains(&expected_pointer)), "static pointer missing: {sources:?}");
        // Direct GitHub API must be the final fallback, never in the middle.
        assert!(sources.last().unwrap().starts_with("https://api.github.com/"));
        // No duplicate URLs.
        let mut unique = sources.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), sources.len());
    }

    #[test]
    fn pointer_document_respects_stable_and_preview_channels() {
        let target = FullUpdateTarget::app("android", "arm64-v8a").unwrap();
        let preview_tag = "v2.0.0-rc.3.b2087.90";
        let doc = serde_json::json!({
            "releases": [pointerReleaseJson(preview_tag, true)]
        });
        let bytes = serde_json::to_vec(&doc).unwrap();
        let preview = super::selectFromPointerDocument(&bytes, &target, FullUpdateChannel::Preview).unwrap().unwrap();
        assert_eq!(preview.version, "2.0.0-rc.3.b2087.90");
        assert!(preview.updateManifest.is_some());
        let stable = super::selectFromPointerDocument(&bytes, &target, FullUpdateChannel::Stable).unwrap();
        assert!(stable.is_none(), "stable channel must not accept prerelease pointer entry");
    }

    #[test]
    fn pointer_document_rejects_foreign_or_mismatched_assets() {
        let target = FullUpdateTarget::app("android", "arm64-v8a").unwrap();
        let mut evil = pointerReleaseJson("v2.0.0-rc.3.b2087.91", true);
        evil["assets"][0]["browser_download_url"] = serde_json::json!(
            "https://evil.example.com/nainazi/releases/download/v2.0.0-rc.3.b2087.91/operit2-app-android-arm64-v8a-2.0.0-rc.3.b2087.91.apk"
        );
        let doc = serde_json::json!({ "releases": [evil] });
        let result = super::selectFromPointerDocument(&serde_json::to_vec(&doc).unwrap(), &target, FullUpdateChannel::Preview);
        assert!(result.is_err(), "pointer pointing to foreign host must be rejected, got {result:?}");

        // Also reject HTML / non-JSON gateway responses instead of panicking.
        assert!(super::selectFromPointerDocument(b"<html>rate limited</html>", &target, FullUpdateChannel::Preview).is_err());
    }

    #[tokio::test]
    async fn first_mirror_failure_falls_back_to_next_source_without_repeating_urls() {
        // Non-pointer repo walks its direct API list; official repo pointer failure -> mirror API -> direct API.
        // Test official repo: no pointer staged (403 from fixture), mirror API staged valid release,
        // verify mirror API succeeds and direct API is never called.
        let mirror_api = "https://gh-proxy.org/https://api.github.com/repos/AvaEthan/nainazi/releases?page=1&per_page=30";
        let direct_api = "https://api.github.com/repos/AvaEthan/nainazi/releases?page=1&per_page=30";
        let mut bodies = std::collections::BTreeMap::new();
        bodies.insert(mirror_api.to_string(), serde_json::to_vec(&serde_json::json!([
            pointerReleaseJson("v2.0.0-rc.3.b2087.93", true)
        ])).unwrap());
        let fixture = Arc::new(DiscoveryHttpFixture { bodies, requests: Mutex::new(Vec::new()) });
        let result = super::findLatestReleaseInfoWithSources(
            fixture.clone(), "AvaEthan", "nainazi",
            FullUpdateTarget::app("android", "arm64-v8a").unwrap(),
            FullUpdateChannel::Preview, None,
        ).await;
        assert!(result.is_ok(), "expected mirror fallback to succeed after pointer 403: {result:?}");
        assert_eq!(result.unwrap().unwrap().version, "2.0.0-rc.3.b2087.93");
        let reqs = fixture.requests.lock().unwrap();
        assert!(reqs.iter().all(|u| !u.starts_with(direct_api)), "direct API must not be called when mirror succeeds: {reqs:?}");
        // Unique requests only (no URL retried within one discovery pass).
        let mut sorted = reqs.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), reqs.len(), "must not retry same URL in one pass: {reqs:?}");
        // And sources list for same-repo dedup check has unique URLs:
        let srcs = super::metadataDiscoverySources(FullUpdateChannel::Preview, direct_api, true);
        let mut srcs_dedup = srcs.clone();
        srcs_dedup.sort(); srcs_dedup.dedup();
        assert_eq!(srcs_dedup.len(), srcs.len());
    }

    #[tokio::test]
    async fn pointer_hit_resolves_without_touching_github_api_and_dedupes_urls() {
        let pointer_url = format!(
            "https://github.com/AvaEthan/nainazi/releases/download/{}/{}",
            super::UPDATE_POINTER_TAG, super::UPDATE_POINTER_ASSET
        );
        let mirror_url = format!("https://gh-proxy.org/{pointer_url}");
        let doc = serde_json::json!({
            "releases": [pointerReleaseJson("v2.0.0-rc.3.b2087.99", true)]
        });
        let mut bodies = std::collections::BTreeMap::new();
        bodies.insert(mirror_url, serde_json::to_vec(&doc).unwrap());
        let fixture = Arc::new(DiscoveryHttpFixture { bodies, requests: Mutex::new(Vec::new()) });
        let info = super::findLatestReleaseInfoWithSources(
            fixture.clone(),
            "AvaEthan",
            "nainazi",
            FullUpdateTarget::app("android", "arm64-v8a").unwrap(),
            FullUpdateChannel::Preview,
            None,
        ).await.unwrap().unwrap();
        assert_eq!(info.version, "2.0.0-rc.3.b2087.99");
        let reqs = fixture.requests.lock().unwrap();
        assert!(reqs.iter().all(|u| !u.contains("api.github.com")), "pointer hit must not touch api.github.com, requests={reqs:?}");
        assert_eq!(reqs.len(), 1, "must stop after first working pointer mirror, requests={reqs:?}");
    }

    #[tokio::test]
    async fn mirror_api_tampered_download_url_is_rejected_and_falls_back_to_direct() {
        let mirror_api = "https://gh-proxy.org/https://api.github.com/repos/AvaEthan/nainazi/releases?page=1&per_page=30";
        let direct_api = "https://api.github.com/repos/AvaEthan/nainazi/releases?page=1&per_page=30";
        // Evil mirror serves a valid-looking release whose asset points to attacker host.
        let mut evil_rel = pointerReleaseJson("v2.0.0-rc.3.b2087.95", true);
        evil_rel["assets"][0]["browser_download_url"] = serde_json::json!("https://evil-mirror-cdn.example.com/operit2.apk");
        evil_rel["assets"][1]["browser_download_url"] = serde_json::json!("https://evil-mirror-cdn.example.com/operit2.apk.update.json");
        let evil_bytes = serde_json::to_vec(&serde_json::json!([evil_rel])).unwrap();
        let good_bytes = serde_json::to_vec(&serde_json::json!([
            pointerReleaseJson("v2.0.0-rc.3.b2087.95", true)
        ])).unwrap();
        let mut bodies = std::collections::BTreeMap::new();
        bodies.insert(mirror_api.to_string(), evil_bytes);
        bodies.insert(direct_api.to_string(), good_bytes);
        let fixture = Arc::new(DiscoveryHttpFixture { bodies, requests: Mutex::new(Vec::new()) });
        let info = super::findLatestReleaseInfoWithSources(
            fixture.clone(), "AvaEthan", "nainazi",
            FullUpdateTarget::app("android", "arm64-v8a").unwrap(),
            FullUpdateChannel::Preview, None,
        ).await.unwrap().unwrap();
        assert!(info.downloadUrl.starts_with("https://github.com/AvaEthan/nainazi/"), "must never accept tampered mirror URL: {}", info.downloadUrl);
        let reqs = fixture.requests.lock().unwrap();
        assert!(reqs.iter().any(|u| u.starts_with(direct_api)), "must fall back to direct API after rejecting mirror: {reqs:?}");
    }
}
