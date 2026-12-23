#[path = "R.rs"]
pub mod R;
pub mod core;
pub mod data;
pub mod plugins;
pub mod services;
pub mod ui;

/// Exposes the runtime package version used by CoreNode compatibility checks.
/// CI bakes the full per-run release version (e.g. 2.0.0-rc.2.b2087.15) via
/// OPERIT_RELEASE_VERSION so the installed build compares equal to its own
/// release tag and reaches UpToDate; local builds keep the manifest version.
pub const CORE_VERSION: &str = match option_env!("OPERIT_RELEASE_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

pub use core::chat::AIMessageManager::AIMessageManager;
pub use operit_providers::chat::EnhancedAIService::EnhancedAIService;
