# nainazi / Nova 接口与运行时契约演进记录

本文件记录 `AvaEthan/nainazi` 分支相对上游 `AAswordman/Operit2` 的有意接口/行为分歧。
合并上游前请先阅读本文件与根目录 `AGENTS.md`，切勿把这些设计当成「冲突残留」改回官方版。

## 规则优先级（三位一体原则）
1. **代码/运行时机制**（可靠性最高）：在核心执行链路上直接实现的硬约束与降级保护。
2. **插件侧强提醒机制**：`product_coach`、`tool_sandbox (tsbx)`、`coding_coach` 等通过 Hook 注入、工具描述与拦截器直接呈现给模型的规则。这是最有效的强提醒渠道。
3. **文档**：信息最完整，但模型不一定读到或遵守，可靠性最低。作为权威参考底本，必须与 1、2 保持同步。

## 2026-12-26 ToolPkg 前置 Hook 超时策略重构
- **背景**：官方实现对所有前置 Hook 超时一律返回 `Err(TOOLPKG_BEFORE_HOOK_TIMEOUT)` 并停止 Hook 链与模型请求，导致 `plan_mode_bundle`、`coding_coach` 等增强插件慢几秒就炸掉整轮对话（监控面板的「未阻塞对话」与真实行为不符）。
- **改动**（核心文件 `core/crates/tool/services/src/tools/packTool/RuntimePackageManager.rs` 与 `core/crates/runtime/application/src/plugins/toolpkg/ToolPkgPreHookTimeout.rs`）：
  - 引入 `ToolPkgHookTimeoutPolicy` 三档分类：`NonBlockingSkip`、`ToolCallFailClosed`、`StrictAbort`。
  - 提示词/工具过滤/输入/展示/摘要 Hook 超时返回 `Ok(None)` 跳过该插件本次结果，继续后续插件与对话。
  - `tool_call_intercept`（沙箱/护栏）超时改为单次工具调用安全失败（`failedInvocation` 给模型并要求重试），**不绕过沙箱也不中断对话**。
  - `before_create` / `before_history_truncate` 超时仍严格中止当前数据操作。
  - 非拦截阶段插件代码抛异常同样降级跳过；`chat_response` 呈现插件失败回退普通气泡。
- **同步更新**：
  - 文档：`plugins/docs/prompt-hooks.md`、`plugins/docs/package_builder/TOOLPKG_FORMAT_GUIDE.md`（自动打包进 PackageBuilder references）。
  - 插件侧强提醒：本机开发工程中的 `coding_coach`、`product_coach` 注入提示词，以及已安装副本。

## 2026-12-26 非阻塞运行时事件入口（Runtime Event Ingress）
- `RuntimeEventQueue.kt`（容量 512，TIME_TICK 限流合并，满队列淘汰非关键遥测，offer 永不抛异常）+ 独立守护摄取线程 `OperitRuntimeEventIngest` + Rust `postRuntimeEvent`（mpsc 容量 256，`try_send` 满返 false 不阻塞宿主回调），根除 `android-java-task` 线程池耗尽导致的 `RejectedExecutionException`。


### Tool lifecycle `mode` field (`intercept` | `observe`)

- `ToolPkgToolLifecycleHookRegistration` (`core/crates/plugin/sdk/src/js_sdk/toolpkg.rs` and `plugins/types/v201/toolpkg.d.ts`) adds optional `mode?: string`.
- Runtime plumbing: `ToolPkgRegisteredFunctionHook.mode` / `ToolPkgFunctionHookRuntime.mode` (`Option<String>`, default `None` = `"intercept"`), validated in `validateFunctionHooks` (only `intercept` or `observe` allowed).
- `ToolPkgToolLifecycleBridge::onToolCallInterceptAsync` skips hooks with `mode == Some("observe")`; observe hooks still receive all lifecycle notifications via the async `deliver` path (`scheduleToolPkgNotification`).
- Timeout policy on `tool_call_intercept` remains `ToolCallFailClosed` for non-observe hooks, returning a single-call failed tool result with explicit retry instructions (never aborting the chat session).
