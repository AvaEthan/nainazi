#!/usr/bin/env python3
"""Structured release notes for Nova prereleases and formal releases.

Produces human-first categorized changelog entries from the commit range since
the previous release tag, keeping build/signing provenance inside collapsed
<details> blocks so the in-app update dialog can render clean structured items.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys
import urllib.request

REPO_SLUG = "AvaEthan/nainazi"
REPO_ROOT = Path(__file__).resolve().parents[2]
UPSTREAM_BASELINE = "28e7c884202e76bbf2105983ce7ddb51a96e9e85"

CATEGORY_ORDER = ["terminal", "feature", "fix"]
CATEGORY_TITLES = {
    "terminal": "终端与后台",
    "feature": "功能与体验",
    "fix": "问题修复",
}

# Non-user-facing scopes: CI wiring, tests, docs and build plumbing never enter the main list.
_NON_USER_SCOPES = ("ci", "test", "tests", "build", "chore(ci)", "deps", "deps(dev)")
_NON_USER_HINTS = (
    "cross-check", "cargo.lock", "lockfile", "robolectric harness",
    "workflow_dispatch", "workflow permissions", "ci environment", "github actions",
    "token secret", "republish-prerelease", "unlock bitflags",
)

# Lightweight phrase translations for common English user-facing commits (no LLM in CI).
_USER_PHRASES = (
    ("keep-screen", "屏幕常亮保持"), ("keepalive", "后台保活"), ("keep-alive", "后台保活"),
    ("wake lock", "唤醒锁与屏幕常亮"), ("screen-on", "屏幕常亮"),
    ("release notes", "更新日志展示"), ("release dialog", "更新弹窗"),
    ("update dialog", "更新弹窗"), ("self-update", "应用自更新"), ("auto update", "自动更新"),
    ("hook timeout", "插件钩子超时保护"), ("hook", "插件扩展机制"),
    ("prompt", "终端命令提示符"), ("dead session", "异常终端会话回收"),
    ("terminal", "终端会话"), ("pty", "终端会话"),
    ("crash", "崩溃问题"), ("memory leak", "内存占用问题"),
    ("anr", "卡顿问题"), ("slow", "响应速度"),
)

# Internal CI tuning / test-only subjects grouped under build rather than polluting user-facing features.
_BUILD_PREFIXES = ("ci(", "ci:", "test(", "test:", "chore(ci", "build(", "build:")
_TERMINAL_HINTS = (
    "proot", "terminal", "shell", "keep-screen", "keepalive", "keep-alive",
    "screen-on", "屏幕", "亮屏", "终端", "孤儿", "进程泄漏", "no_git_repo",
    "sessionid", "hiddenexec", "hook timeout", "钩子超时",
)
_WORD_HINT_RE = re.compile(r"\b(?:pty|hooks?|anr|proot)\b", re.IGNORECASE)


def run_git(args: list[str], cwd: Path | None = None) -> str:
    return subprocess.check_output(
        ["git", *args], cwd=str(cwd or REPO_ROOT), text=True,
        encoding="utf-8", errors="replace", stderr=subprocess.DEVNULL,
    ).strip("\r\n")


def extract_changelog(message: str) -> str:
    """Extract only the Changelog section (stop at next heading or git trailer)."""
    lines = message.replace("\r\n", "\n").split("\n")
    start = None
    for idx, line in enumerate(lines):
        if re.match(r"^#{1,3}\s*Changelog\s*$", line, re.IGNORECASE):
            start = idx + 1
            break
    if start is None:
        return ""
    collected: list[str] = []
    for line in lines[start:]:
        stripped = line.strip()
        if re.match(r"^#{1,6}\s+", stripped):
            break
        if re.match(r"^(Co-authored-by|Signed-off-by|Reviewed-by|Tested-by|Refs|Closes)\s*:", stripped, re.IGNORECASE):
            break
        collected.append(line)
    text = "\n".join(collected).strip()
    # Preserve line breaks so multi-line Changelog bullets can each be displayed.
    lines_out = [re.sub(r"[ \t]+", " ", ln).strip() for ln in text.split("\n") if ln.strip()]
    return "\n".join(lines_out).strip()


def clean_subject(subject: str) -> tuple[str, str]:
    """Return (clean_text_without_conventional_prefix, conventional_type)."""
    m = re.match(r"^(feat|fix|perf|refactor|ci|test|chore|docs|style|build)(?:\(([^)]+)\))?!?:\s*(.*)$", subject.strip(), re.IGNORECASE)
    if m:
        return (m.group(3).strip() or subject.strip()), m.group(1).lower()
    return subject.strip(), ""


def classify(subject: str, body_text: str) -> str:
    lower_subj = subject.lower()
    if lower_subj.startswith(_BUILD_PREFIXES) or re.match(r"^docs[(:]", lower_subj):
        return "build"
    ctype = clean_subject(subject)[1]
    blob = (subject + " " + body_text).lower()
    if any(h in blob for h in _TERMINAL_HINTS) or _WORD_HINT_RE.search(subject + " " + body_text):
        return "terminal"
    if ctype in ("feat", "perf") or "sync" in lower_subj:
        return "feature"
    return "fix"


def _has_cjk(s: str) -> bool:
    return any('一' <= ch <= '鿿' for ch in s)

# Scope -> Chinese module name used when an English commit lacks a Chinese Changelog.
_SCOPE_ZH = {
    "update": "应用更新", "updater": "应用更新", "release": "版本发布",
    "toolpkg": "插件系统", "plugin": "插件系统", "plugins": "插件系统",
    "tool": "工具调用", "tools": "工具调用", "mcp": "工具调用",
    "chat": "聊天体验", "message": "消息渲染", "ui": "界面交互", "ux": "界面交互",
    "terminal": "终端会话", "pty": "终端会话", "shell": "终端会话",
    "settings": "设置页", "model": "模型配置", "provider": "模型接口", "llm": "模型接口",
    "sync": "数据同步", "backup": "备份恢复", "workspace": "工作区",
    "android": "安卓端", "ios": "苹果端", "windows": "Windows 端", "web": "网页端",
    "theme": "主题外观", "flutter": "应用界面", "package": "扩展包管理",
}

# Phrase translations ordered by specificity; each (english regex, chinese phrase).
_PHRASE_ZH = [
    (r"parallel download", "并行下载"), (r"mirror speed|mirror.*rank", "镜像测速与排序"),
    (r"mounted handler", "页面挂载状态"), (r"detail retry", "详情页重试"),
    (r"truncated error|error summary", "错误摘要展示"), (r"issue card|issue registry", "问题卡片与状态"),
    (r"metadata read", "元数据读取"), (r"reload", "热重载刷新"), (r"orphan issue", "孤立报错条目"),
    (r"filter.*verbose|noisy.*log|verbose file", "冗余日志过滤与降噪"),
    (r"file i/o|file io|state lock", "文件读写与状态锁占用"),
    (r"package_log|package log", "插件日志记录"), (r"banner", "顶部提示条"),
    (r"self-update|auto update", "自动更新"), (r"download", "下载"), (r"upload", "上传"),
    (r"crash", "崩溃"), (r"anr", "卡顿"), (r"timeout", "超时"), (r"leak", "泄漏"),
    (r"memory", "内存占用"), (r"cache", "缓存"), (r"token", "令牌计数"),
    (r"webview", "内嵌网页"), (r"keyboard", "键盘输入"), (r"scroll", "滚动"),
    (r"thinking", "思考链展示"), (r"markdown", "Markdown 渲染"), (r"theme", "主题外观"),
    (r"\bhooks?\b", "扩展钩子"), (r"scheduler", "任务调度"),
    (r"http", "网络请求"), (r"proxy", "网络代理"), (r"connection", "连接稳定性"),
    (r"session", "会话管理"), (r"dialog", "弹窗交互"), (r"button", "按钮交互"),
    (r"layout", "界面布局"), (r"overflow", "内容溢出"), (r"code-update", "代码更新检测"),
]

def chinese_item_from_english(subject: str, ctype: str, scope: str) -> str:
    """Render a Chinese-readable summary for an English commit without hiding its real changes."""
    clean_subj = clean_subject(subject)[0].strip()
    body = re.sub(r"^(?:feat|fix|perf|refactor|chore|style|build)(?:\([^)]+\))?!?:\s*", "", clean_subj, flags=re.IGNORECASE).lower()
    module = _SCOPE_ZH.get(scope) or ("界面交互" if scope.startswith("ui") else "应用功能")
    matched: list[str] = []
    for pat, zh in _PHRASE_ZH:
        if re.search(r"(?<![a-zA-Z0-9])(?:" + pat + r")(?![a-zA-Z0-9])", body, re.IGNORECASE) and zh not in matched:
            matched.append(zh)
        if len(matched) >= 4:
            break
    if ctype == "fix":
        if matched:
            return f"{module}：修复{'、'.join(matched[:3])}相关问题"
        # Strip generic verbs and show a clean Chinese fallback with key identifier
        ident = re.search(r"`([^`]+)`|([a-z][a-zA-Z]{3,}\.[a-zA-Z]+)", clean_subj)
        extra = f"（{ident.group(1) or ident.group(2)}）" if ident else ""
        return f"{module}：修复运行中的异常与稳定性问题{extra}"
    if ctype == "perf":
        detail = "、".join(matched[:3]) if matched else "运行效率"
        return f"{module}：优化{detail}性能与响应速度"
    if matched:
        detail = "、".join(matched[:3])
        return f"{module}：新增与完善{detail}相关功能"
    return f"{module}：新增功能与体验改进"


def _contains_non_user_hint(text: str) -> bool:
    low = text.lower()
    for h in _NON_USER_HINTS:
        if h in low:
            return True
    return bool(_NON_USER_RE.search(low))


_NON_USER_RE = re.compile(r"\b(?:mock window|stub window|stub mock|export ndk|ci round|quick gate ci|ndk cc|ndk cxx)\b", re.IGNORECASE)


def _truncate_clean(text: str, limit: int = 90) -> str:
    if len(text) <= limit:
        return text
    cut = text[:limit]
    # Prefer natural Chinese punctuation boundary
    best_pos = -1
    for sep in ("。", "；", "，", "、"):
        pos = cut.rfind(sep)
        if pos > best_pos:
            best_pos = pos
    if best_pos >= 20:
        return cut[:best_pos].strip("。；，、 ")
    # Do not split inside an ASCII word/identifier
    if limit < len(text) and (text[limit - 1].isascii() and (text[limit - 1].isalnum() or text[limit - 1] == "_")) and (text[limit].isascii() and (text[limit].isalnum() or text[limit] == "_")):
        m = re.search(r"\s+\S+$", cut)
        if m:
            cut = cut[:m.start()]
        else:
            # No space before the cut point: rewind to previous non-word character if any
            w = re.search(r"\W(?=\w+$)", cut)
            if w and w.start() > 0:
                cut = cut[:w.start() + 1]
    return cut.strip("。；，、 ")


def _clean_changelog_line(line: str) -> str:
    """Strip list marker / markdown emphasis and return the original text verbatim (no truncation)."""
    t = re.sub(r"^\s*(?:[-*\u2022]|\d+[.)])\s+", "", (line or "").strip())
    return t.replace(chr(96), "").replace("**", "").strip()


def _is_intro_header_line(raw_line: str) -> bool:
    """Non-bullet intro lines ending with a colon (e.g. '本次更新：') are labels, not changelog items."""
    st = (raw_line or "").strip()
    if re.match(r"^\s*(?:[-*\u2022]|\d+[.)])\s+", st):
        return False
    return st.endswith(("：", ":"))


def _changelog_display_lines(changelog: str) -> list[str]:
    """Expand a Changelog block into ordered, verbatim user-facing items without dropping real lines."""
    out: list[str] = []
    for ln in (changelog or "").splitlines():
        if not ln.strip() or _is_intro_header_line(ln):
            continue
        cleaned = _clean_changelog_line(ln)
        if cleaned:
            out.append(cleaned)
    return out


def summarize_for_user(subject: str, changelog: str, body_text: str = "") -> tuple[str, bool]:
    """Return (user_text, is_user_facing).

    Show real Changelog items / commit subjects verbatim (no colon chopping, no phrase-dictionary
    rewriting, no arbitrary char truncation). Only CI/test/mock/docs/build noise is hidden.
    """
    ctype_m = re.match(r"^(feat|fix|perf|refactor|ci|test|chore|docs|style|build)(?:\(([^)]+)\))?!?:", subject.strip(), re.IGNORECASE)
    ctype = ctype_m.group(1).lower() if ctype_m else ""
    scope = (ctype_m.group(2) or "").strip().lower() if ctype_m else ""
    clean_subj = clean_subject(subject)[0].strip()

    non_user_scope = scope in _NON_USER_SCOPES or ctype in ("ci", "test", "docs") or scope.startswith("test") or scope == "mock" or scope.startswith("mock-")
    if non_user_scope or classify(subject, body_text) == "build":
        return clean_subj, False

    if changelog.strip():
        items = _changelog_display_lines(changelog)
        if items:
            first = items[0]
            if _has_cjk(first):
                return first, True
            return chinese_item_from_english(f"{ctype}({scope}): {first}", ctype, scope), True

    text = re.sub(r"\s*\(#\d+\)\s*$", "", clean_subj).strip(" 。")
    if _has_cjk(text):
        return (text if text else clean_subj), True
    return chinese_item_from_english(text or clean_subj, ctype, scope), True


_RELEASE_TAG_RE = re.compile(r"^v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?\.b\d+\.\d+$")


def _is_release_tag(tag: str) -> bool:
    """Release tags follow v<version>.b<run>.<attempt> (e.g. v2.0.0-rc.3.b2087.58).

    Non-build tags such as branch markers do not match this naming rule.
    """
    return bool(_RELEASE_TAG_RE.match(tag.strip()))


def _run_git_checked(args: list[str], cwd: Path) -> str:
    proc = subprocess.run(
        ["git", *args], cwd=str(cwd), text=True,
        encoding="utf-8", errors="replace", capture_output=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed ({proc.returncode}): {proc.stderr.strip()}")
    return proc.stdout.strip("\r\n")


def _is_ancestor(maybe_ancestor: str, descendant: str, cwd: Path) -> bool:
    """Return True/False only for git merge-base exit codes 0/1; raise otherwise."""
    proc = subprocess.run(
        ["git", "merge-base", "--is-ancestor", maybe_ancestor, descendant],
        cwd=str(cwd), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    if proc.returncode == 0:
        return True
    if proc.returncode == 1:
        return False
    raise RuntimeError(
        f"git merge-base --is-ancestor {maybe_ancestor} {descendant} failed ({proc.returncode}): {proc.stderr.strip()}"
    )


def _tag_commit_sha(tag: str, cwd: Path) -> str:
    """Resolve tag to commit sha; skip only explicitly verified non-commit tag objects."""
    obj_type = _run_git_checked(["cat-file", "-t", f"refs/tags/{tag}"], cwd)
    if obj_type not in ("commit", "tag"):
        return ""
    return _run_git_checked(["rev-parse", f"refs/tags/{tag}^{{commit}}"], cwd)


def _http_get_json(url: str):
    req = urllib.request.Request(
        url,
        headers={"User-Agent": "operit-release-notes", **({"Authorization": "Bearer " + os.environ["GITHUB_TOKEN"]} if os.environ.get("GITHUB_TOKEN") else {})},
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _best_local_ancestor(tags: list[str], head_sha: str, cwd: Path) -> tuple[str, str] | None:
    best: tuple[str, str] | None = None
    best_count = -1
    for tag in tags:
        sha = _tag_commit_sha(tag, cwd)
        if not sha:
            continue
        if sha == head_sha or not _is_ancestor(sha, head_sha, cwd):
            continue
        count = int(_run_git_checked(["rev-list", "--count", f"{sha}..{head_sha}"], cwd))
        if best is None or count < best_count:
            best, best_count = (sha, tag.lstrip("v")), count
    return best


def resolve_previous_base(head_sha: str, cwd: Path | None = None) -> tuple[str | None, str]:
    """Resolve the most recent release tag that is a strict ancestor of head_sha.

    Returns (base_sha, label), or (None, "") only when all confirmed release tags
    are verified non-ancestors of head_sha (or no release tag exists at all).
    Git/network/API failures raise instead of falling back to an unverified range.
    """
    cwd = cwd or REPO_ROOT
    tags = sorted({t.strip() for t in _run_git_checked(["tag", "--list"], cwd).splitlines() if _is_release_tag(t)})
    if tags:
        local_best = _best_local_ancestor(tags, head_sha, cwd)
        if local_best is not None:
            return local_best

    # Local tags had no verified ancestor (or none locally): consult published releases.
    data = _http_get_json(f"https://api.github.com/repos/{REPO_SLUG}/releases?per_page=100")
    if not isinstance(data, list):
        raise RuntimeError(f"Unexpected GitHub releases API payload: {type(data).__name__}")
    remote_tags = []
    for rel in data:
        if isinstance(rel, dict) and not rel.get("draft"):
            tag = rel.get("tag_name")
            if isinstance(tag, str) and _is_release_tag(tag) and tag not in tags:
                remote_tags.append(tag)

    # Ensure missing remote release tags exist locally via checked fetch.
    missing = [t for t in remote_tags if _run_git_checked(["tag", "--list", t], cwd) != t]
    if missing:
        refspecs = [f"refs/tags/{t}:refs/tags/{t}" for t in missing]
        _run_git_checked(["fetch", "--no-tags", "origin", *refspecs], cwd)

    all_tags = sorted(set(tags) | set(remote_tags))
    best = _best_local_ancestor(all_tags, head_sha, cwd)
    if best is not None:
        return best
    return None, ""


def collect_commits(head_sha: str, cwd: Path | None = None, base_sha: str | None = None,
                    max_items: int = 0) -> tuple[list[dict], str | None, str]:
    """Collect commits in base..head (or all commits reachable from head when base is None).

    Never substitutes a different range on failure. When base..head is empty
    (e.g. merge-only range with --no-merges), reports an empty commit list
    with prev_label intact so the caller renders a truthful empty section.
    """
    cwd = cwd or REPO_ROOT
    # Ensure full history and release tags exist BEFORE resolving base so shallow CI checkouts never miss commits.
    if _run_git_checked(["rev-parse", "--is-shallow-repository"], cwd) == "true":
        _run_git_checked(["fetch", "--unshallow", "--tags", "origin"], cwd)
    prev_label = ""
    if base_sha is None:
        base_sha, prev_label = resolve_previous_base(head_sha, cwd)
    else:
        # 显式传入 base_sha 时也给出对应版本标签（若可解析）
        for t in _run_git_checked(["tag", "--points-at", base_sha], cwd).splitlines():
            if _is_release_tag(t):
                prev_label = t.strip().lstrip("v")
                break
    _run_git_checked(["cat-file", "-e", head_sha], cwd)
    if base_sha:
        try:
            _run_git_checked(["cat-file", "-e", base_sha], cwd)
        except RuntimeError:
            _run_git_checked(["fetch", "--no-tags", "origin", base_sha, head_sha], cwd)
            _run_git_checked(["cat-file", "-e", base_sha], cwd)
    range_spec = f"{base_sha}..{head_sha}" if base_sha else head_sha
    args = ["log", "--no-merges", "--format=%H%x1f%s%x1f%b%x1e"]
    if max_items and max_items > 0:
        args.append(f"--max-count={max_items}")
    args.append(range_spec)
    raw = run_git(args, cwd)
    commits: list[dict] = []
    for record in raw.split("\x1e"):
        record = record.strip("\r\n")
        if not record.strip() or "\x1f" not in record:
            continue
        parts = record.split("\x1f", 2)
        if len(parts) < 3:
            continue
        sha, subject, body = parts
        short = sha[:7]
        cl = extract_changelog(body)
        clean_subj, _ = clean_subject(subject)
        summary, user_facing = summarize_for_user(subject, cl, body)
        multi_lines = _changelog_display_lines(cl) if user_facing else []
        if multi_lines:
            summary = multi_lines[0]
        entry = {
            "sha": sha, "short": short, "subject": subject, "cleanSubject": clean_subj,
            "summary": summary, "userFacing": user_facing, "category": classify(subject, summary),
            "url": f"https://github.com/{REPO_SLUG}/commit/{sha}",
        }
        if multi_lines:
            entry["multiLines"] = multi_lines
        commits.append(entry)
    return commits, base_sha, prev_label


def format_changelog_markdown(commits: list[dict], prev_label: str = "") -> str:
    """Render plain-text friendly categorized notes (no # headings or backticks in main list)."""
    user_items = [it for it in commits if it.get("userFacing", it.get("category") != "build") and it.get("category") != "build"]
    def _lines_of(it: dict) -> list[str]:
        ml = it.get("multiLines")
        if isinstance(ml, list) and ml:
            rendered: list[str] = []
            subject = str(it.get("cleanSubject") or "")
            ctype_m = re.match(r"^(feat|fix|perf)", subject.strip(), re.IGNORECASE)
            ctype = ctype_m.group(1).lower() if ctype_m else "fix"
            scope_m = re.match(r"^[a-z]+\(([^)]+)\)", subject.strip(), re.IGNORECASE)
            scope = scope_m.group(1).strip().lower() if scope_m else ""
            for raw_line in ml:
                line = str(raw_line).replace("`", "").replace("**", "").strip()
                line = re.sub(r"^[-*•]\s+", "", line).strip()
                if not line or _is_intro_header_line(line):
                    continue
                if _has_cjk(line):
                    rendered.append(line)
                else:
                    rendered.append(chinese_item_from_english(f"{ctype}({scope}): {line}", ctype, scope))
            if rendered:
                return rendered
        return [it["summary"].replace("`", "").strip()]
    total_items = sum(len(_lines_of(it)) for it in user_items)
    header = f"本次更新（共 {total_items} 项改进）"
    out = [header]
    if prev_label:
        out.append(f"对比上一版本 {prev_label}")
    out.append("")
    if not user_items:
        out.append("- 本次主要进行了内部稳定性优化与构建调整。")
        out.append("")
        return "\n".join(out)
    groups: dict[str, list[dict]] = {key: [] for key in CATEGORY_ORDER}
    for item in user_items:
        cat = item.get("category", "fix")
        groups[cat if cat in groups else "fix"].append(item)
    for key in CATEGORY_ORDER:
        items = groups[key]
        if not items:
            continue
        out.append(CATEGORY_TITLES[key])
        for it in items:
            for clean_txt in _lines_of(it):
                out.append(f"- {clean_txt}")
        out.append("")
    return "\n".join(out).rstrip()


def build_full_release_notes(
    *,
    build_number: int,
    head_sha: str,
    digest: str,
    signer: str,
    run_url: str,
    repo_root: Path | None = None,
    prev_label_override: str = "",
) -> str:
    """Full Nova prerelease body with structured changelog first and metadata collapsed."""
    cwd = repo_root or REPO_ROOT
    commits, base_sha, prev_label = collect_commits(head_sha, cwd)
    if prev_label_override:
        prev_label = prev_label_override
    changelog_section = format_changelog_markdown(commits, prev_label)
    short = head_sha[:7]
    prev_line = f"- 对比基线：{prev_label}" if base_sha else "- 对比范围：最近提交（未找到更早 release tag）"
    commit_list = "\n".join(
        f"- {it['cleanSubject']}（{it['short']}）" for it in commits
    ) or "- 无提交记录"
    meta = f"""<details>
<summary>版本与构建信息（点击展开）</summary>

- 当前提交：{short}（https://github.com/{REPO_SLUG}/commit/{head_sha}）
{prev_line}
- 构建号：build {build_number}
- 维护仓库与分支：{REPO_SLUG} main
- 上游参考基线 (v2.0.0-rc.2)：{UPSTREAM_BASELINE}
- 应用身份：app.operit.test / Operit Nova
- 签名方式：用户 release 签名（非 debug keystore）
- APK SHA256：{digest}
- 签名证书 SHA256：{signer}
- CI 构建记录：{run_url}

</details>"""
    all_commits_block = f"""<details>
<summary>全部提交记录（{len(commits)} 个）</summary>

{commit_list}

</details>"""
    footer = "注：内部 CI 环境与测试辅助调整已折叠在上方提交记录中。"
    return f"{changelog_section}\n\n{meta}\n\n{all_commits_block}\n\n{footer}\n"


def build_incremental_release_notes(run_ids: list[str], version: str, repo_root: Path | None = None) -> str:
    """Formal release notes for incremental.py (replaces bare Build runs list)."""
    cwd = repo_root or REPO_ROOT
    head_sha = run_git(["rev-parse", "HEAD"], cwd)
    commits, base_sha, prev_label = collect_commits(head_sha, cwd)
    changelog_section = format_changelog_markdown(commits, prev_label)
    short = head_sha[:7]
    build_links = "\n".join(
        f"- CI 构建记录：https://github.com/{REPO_SLUG}/actions/runs/{rid}" for rid in run_ids
    )
    commit_list = "\n".join(
        f"- {it['cleanSubject']}（{it['short']}）" for it in commits
    ) or "- 无提交记录"
    return f"""{changelog_section}

<details>
<summary>版本与构建信息（点击展开）</summary>

- 当前提交：{short}（https://github.com/{REPO_SLUG}/commit/{head_sha}）
- 构建版本：{version}
{build_links}

</details>

<details>
<summary>全部提交记录（{len(commits)} 个）</summary>

{commit_list}

</details>
"""


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--head", default=None)
    parser.add_argument("--build-number", type=int, default=int(os.environ.get("GITHUB_RUN_NUMBER", "0")))
    parser.add_argument("--base-sha", default=None)
    parser.add_argument("--out", default=None)
    args = parser.parse_args()
    head = args.head or run_git(["rev-parse", "HEAD"])
    commits, base_sha, prev_label = collect_commits(head, base_sha=args.base_sha)
    text = format_changelog_markdown(commits, prev_label)
    if args.out:
        Path(args.out).write_text(text, encoding="utf-8")
    else:
        print(text)
