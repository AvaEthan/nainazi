use crate::data::preferences::ApiPreferences::ApiPreferences;
use operit_host_api::TimeUtils::currentTimeMillis;
use operit_tools::tools::packTool::RuntimePackageManager::{
    toolPkgHookTimeoutPolicy, RuntimePackageManager, ToolPkgHookTimeoutPolicy,
};

use std::collections::HashMap;
use tokio::sync::Mutex;

/// Each plugin shares its own allowance across its sequential hooks in one dispatch.
pub struct ToolPkgPreHookTimeout {
    limitMillis: u64,
    remaining: Mutex<HashMap<String, u64>>,
}

impl ToolPkgPreHookTimeout {
    /// Reads the per-plugin allowance from the persisted ToolPkg pre-hook timeout preference.
    pub fn fromPreferences(manager: &RuntimePackageManager) -> Result<Self, String> {
        let seconds = ApiPreferences::withStorage(manager.storageHost())
            .getToolPkgPreHookTimeoutSeconds()
            .map_err(|error| format!("Before-hook timeout preference read failed: {error}"))?;
        Ok(Self::fromSeconds(seconds))
    }

    /// Sets the allowance without charging time spent waiting for other plugins.
    pub fn fromSeconds(seconds: i32) -> Self {
        Self {
            limitMillis: seconds.clamp(1, 60) as u64 * 1000,
            remaining: Mutex::new(HashMap::new()),
        }
    }

    /// Reports whether a hook stage runs under the per-plugin timeout policy.
    fn stageCreatesDeadline(stage: &str) -> bool {
        matches!(
            stage,
            "before_process"
                | "before_prepare_history"
                | "before_finalize_prompt"
                | "before_send_to_model"
                | "before_prepare_summary_prompt"
                | "before_compose_system_prompt"
                | "compose_system_prompt_sections"
                | "build_tool_prompt"
                | "before_compose_tool_prompt"
                | "filter_tool_prompt_items"
                | "filter_tool_call_tools"
        )
    }

    /// Creates a budget only for explicitly declared pre-action hook stages.
    pub fn forStage(stage: &str, manager: &RuntimePackageManager) -> Result<Option<Self>, String> {
        if Self::stageCreatesDeadline(stage) {
            Self::fromPreferences(manager).map(Some)
        } else {
            Ok(None)
        }
    }

    /// Executes a hook under its stage policy. Non-critical timeouts degrade to a skip (None)
    /// instead of aborting the chat; interception timeouts fail only the single tool call.
    pub async fn runHook(
        budget: Option<&Self>,
        manager: &RuntimePackageManager,
        packageName: &str,
        functionName: &str,
        event: &str,
        stage: &str,
        hookId: &str,
        functionSource: Option<&str>,
        payload: serde_json::Value,
    ) -> Result<Option<String>, String> {
        let policy = toolPkgHookTimeoutPolicy(stage);
        match budget {
            Some(budget) => {
                let timeout = match budget.remainingMillis(packageName, 0).await {
                    Some(timeout) => timeout,
                    None => {
                        return Self::handleTimeout(manager, packageName, hookId, stage, policy);
                    }
                };
                let started = currentTimeMillis();
                let result = manager
                    .runToolPkgMainHookWithTimeoutMillis(
                        packageName,
                        functionName,
                        event,
                        Some(stage),
                        Some(hookId),
                        functionSource,
                        payload,
                        None,
                        None,
                        None,
                        timeout,
                    )
                    .await;
                let elapsed = currentTimeMillis().saturating_sub(started).max(0) as u64;
                // Only treat as a fresh timeout when the hook actually produced a mutation
                // (Ok(Some(_))) after exceeding its budget. Inner timeouts already handled by
                // RuntimePackageManager return Ok(None) (skip) or Err (fail-closed/strict),
                // so checking only Ok(Some(_)) avoids duplicate Toast notifications.
                if budget.remainingMillis(packageName, elapsed).await.is_none()
                    && matches!(result, Ok(Some(_)))
                {
                    return Self::handleTimeout(manager, packageName, hookId, stage, policy);
                }
                resolve_hook_result_with_policy(manager, packageName, hookId, stage, policy, result)
            }
            None => {
                let result = manager
                    .runToolPkgMainHook(
                        packageName,
                        functionName,
                        event,
                        Some(stage),
                        Some(hookId),
                        functionSource,
                        payload,
                        None,
                        None,
                        None,
                    )
                    .await;
                resolve_hook_result_with_policy(manager, packageName, hookId, stage, policy, result)
            }
        }
    }

    /// Converts a timeout outcome into the stage's non-blocking or strict behavior.
    fn handleTimeout(
        manager: &RuntimePackageManager,
        packageName: &str,
        hookId: &str,
        stage: &str,
        policy: ToolPkgHookTimeoutPolicy,
    ) -> Result<Option<String>, String> {
        match policy {
            ToolPkgHookTimeoutPolicy::NonBlockingSkip => {
                manager.reportToolPkgHookTimeoutSkipped(packageName, hookId, stage);
                Ok(None)
            }
            ToolPkgHookTimeoutPolicy::ToolCallFailClosed => Err(
                manager.reportToolPkgInterceptTimeoutFailure(packageName, hookId, stage),
            ),
            ToolPkgHookTimeoutPolicy::StrictAbort => {
                Err(manager.reportToolPkgHookTimeout(packageName, hookId, stage))
            }
        }
    }

    // Result resolution is delegated to resolve_hook_result_with_policy below.

    /// Deducts only the current invocation. Never hold the lock across plugin execution.
    async fn remainingMillis(&self, package: &str, elapsed: u64) -> Option<u64> {
        let mut remaining = self.remaining.lock().await;
        let millis = remaining.get(package).copied().unwrap_or(self.limitMillis)
            .saturating_sub(elapsed);
        if elapsed > 0 {
            remaining.insert(package.to_owned(), millis);
        }
        (millis > 0).then_some(millis)
    }
}

/// Pure policy decision for a completed hook result. Only NonBlockingSkip degrades Err into Ok(None);
/// ToolCallFailClosed and StrictAbort (including inner TOOLPKG_BEFORE_HOOK_TIMEOUT errors) always return Err.
#[allow(non_snake_case)]
fn resolveHookResultByPolicy(
    policy: ToolPkgHookTimeoutPolicy,
    result: Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if policy == ToolPkgHookTimeoutPolicy::NonBlockingSkip => {
            let _ = error;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Logs non-critical skips and applies the pure policy decision.
#[allow(non_snake_case)]
fn resolve_hook_result_with_policy(
    _manager: &RuntimePackageManager,
    packageName: &str,
    hookId: &str,
    stage: &str,
    policy: ToolPkgHookTimeoutPolicy,
    result: Result<Option<String>, String>,
) -> Result<Option<String>, String> {
    if let Err(error) = &result {
        if policy == ToolPkgHookTimeoutPolicy::NonBlockingSkip {
            operit_util::AppLogger::AppLogger::w(
                "ToolPkgPreHook",
                &format!("Skipping plugin hook {packageName}:{hookId} on stage {stage} after failure: {error}"),
            );
        }
    }
    resolveHookResultByPolicy(policy, result)
}

#[cfg(test)]
mod tests {
    use super::{
        toolPkgHookTimeoutPolicy, resolveHookResultByPolicy, ToolPkgHookTimeoutPolicy,
        ToolPkgPreHookTimeout,
    };

    /// Keeps after-event notifications and custom notification stages outside the before-hook deadline policy.
    /// Inner JS-engine timeout errors (TOOLPKG_BEFORE_HOOK_TIMEOUT: ...) must NEVER be swallowed
    /// into Ok(None) on guardrail or strict lifecycle stages, or intercepts would fail open.
    #[test]
    fn inner_timeout_errors_propagate_for_fail_closed_and_strict_stages() {
        let timeout_err = Err("TOOLPKG_BEFORE_HOOK_TIMEOUT: guard timed out".to_string());
        assert!(resolveHookResultByPolicy(ToolPkgHookTimeoutPolicy::ToolCallFailClosed, timeout_err.clone()).is_err());
        assert!(resolveHookResultByPolicy(ToolPkgHookTimeoutPolicy::StrictAbort, timeout_err).is_err());
        assert_eq!(
            resolveHookResultByPolicy(ToolPkgHookTimeoutPolicy::NonBlockingSkip, Err("TOOLPKG_BEFORE_HOOK_TIMEOUT: prompt timed out".into())),
            Ok(None)
        );
        assert!(resolveHookResultByPolicy(ToolPkgHookTimeoutPolicy::ToolCallFailClosed, Err("script crash".into())).is_err());
    }

    #[test]
    fn timeout_policy_classifies_chat_enhancements_vs_guards_vs_lifecycle() {
        assert_eq!(toolPkgHookTimeoutPolicy("filter_tool_call_tools"), ToolPkgHookTimeoutPolicy::NonBlockingSkip);
        assert_eq!(toolPkgHookTimeoutPolicy("before_send_to_model"), ToolPkgHookTimeoutPolicy::NonBlockingSkip);
        assert_eq!(toolPkgHookTimeoutPolicy("before_finalize_prompt"), ToolPkgHookTimeoutPolicy::NonBlockingSkip);
        assert_eq!(toolPkgHookTimeoutPolicy("submit_requested"), ToolPkgHookTimeoutPolicy::NonBlockingSkip);
        assert_eq!(toolPkgHookTimeoutPolicy("tool_call_intercept"), ToolPkgHookTimeoutPolicy::ToolCallFailClosed);
        assert_eq!(toolPkgHookTimeoutPolicy("before_create"), ToolPkgHookTimeoutPolicy::StrictAbort);
        assert_eq!(toolPkgHookTimeoutPolicy("before_history_truncate"), ToolPkgHookTimeoutPolicy::StrictAbort);
    }

    #[test]
    fn notification_stages_do_not_create_deadlines() {
        for stage in [
            "after_process",
            "after_prepare_history",
            "after_compose_system_prompt",
            "after_compose_tool_prompt",
            "after_generate_summary",
            "custom_notification",
        ] {
            assert!(
                !ToolPkgPreHookTimeout::stageCreatesDeadline(stage),
                "{stage}"
            );
        }
    }

    /// Interleaved plugins cannot consume or refresh each other's allowance.
    #[tokio::test]
    async fn pre_hook_budgets_are_isolated_by_plugin() {
        assert!(ToolPkgPreHookTimeout::stageCreatesDeadline("filter_tool_call_tools"));
        let budget = ToolPkgPreHookTimeout::fromSeconds(4);
        assert_eq!(budget.remainingMillis("a", 3500).await, Some(500));
        assert_eq!(budget.remainingMillis("b", 0).await, Some(4000));
        assert_eq!(budget.remainingMillis("b", 3900).await, Some(100));
        assert_eq!(budget.remainingMillis("a", 0).await, Some(500));
        assert_eq!(budget.remainingMillis("a", 500).await, None);
        assert_eq!(budget.remainingMillis("a", 0).await, None);
        assert_eq!(budget.remainingMillis("b", 0).await, Some(100));
    }

    /// New dispatches start with the configured allowance bounded to 1 to 60 seconds.
    #[tokio::test]
    async fn pre_hook_duration_bounds() {
        for (seconds, maximum) in [(0, 1000), (4, 4000), (61, 60000)] {
            let budget = ToolPkgPreHookTimeout::fromSeconds(seconds);
            assert_eq!(budget.remainingMillis("a", 0).await, Some(maximum));
            assert_eq!(budget.remainingMillis("a", maximum + 1).await, None);
        }
    }
}
