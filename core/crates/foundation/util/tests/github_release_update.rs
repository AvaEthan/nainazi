//! Regressions for the fork's per-run release tags and staged asset naming.
//!
//! Uses only the public API: integration tests compile the library without
//! `cfg(test)`, so the crate's internal unit-test modules (currently rotted
//! against the VisualFileSystem refactor) are not required to build.

use operit_util::GithubReleaseUtil::{FullUpdateTarget, GithubReleaseUtil};

#[test]
fn per_run_build_tags_parse_and_order_above_the_base_version() {
    // Legacy '-b' tags (semver allows '-' inside prerelease identifiers).
    assert!(GithubReleaseUtil::compareVersions("v2.0.0-rc.2-b2087.12", "2.0.0-rc.2").unwrap() > 0);
    // Staged '.b' tags extend the existing prerelease segment.
    assert!(GithubReleaseUtil::compareVersions("v2.0.0-rc.2.b2087.13", "2.0.0-rc.2").unwrap() > 0);
    assert!(
        GithubReleaseUtil::compareVersions("v2.0.0-rc.2.b2087.13", "2.0.0-rc.2.b2087.12").unwrap()
            > 0
    );
    // A stable per-run tag is a prerelease of its stable version.
    assert!(GithubReleaseUtil::compareVersions("2.0.0", "2.0.0-b2087.13").unwrap() > 0);
}

#[test]
fn staged_asset_names_match_the_full_tag_version() {
    let target = FullUpdateTarget::app("android", "arm64-v8a").unwrap();
    assert_eq!(
        target.assetNameForVersion("v2.0.0-rc.2.b2087.13").unwrap(),
        "operit2-app-android-arm64-v8a-2.0.0-rc.2.b2087.13.apk"
    );
    assert_eq!(
        target.assetNameForVersion("v2.0.0-b2087.13").unwrap(),
        "operit2-app-android-arm64-v8a-2.0.0-b2087.13.apk"
    );
    // The old base-version asset name must not satisfy a per-run tag.
    assert_ne!(
        target.assetNameForVersion("v2.0.0-rc.2.b2087.13").unwrap(),
        "operit2-app-android-arm64-v8a-2.0.0-rc.2.apk"
    );
}

#[test]
fn invalid_tags_are_still_rejected() {
    assert!(GithubReleaseUtil::compareVersions("2.0", "2.0.0").is_err());
    assert!(GithubReleaseUtil::compareVersions("2.0.0-preview..1", "2.0.0").is_err());
    assert!(GithubReleaseUtil::compareVersions("2.0.0+build+extra", "2.0.0").is_err());
}
