"""Contract tests for ToolPkg fullscreen reload flags and chat activation error surfacing.

Run with no args against the worktree, or pass a git ref to test a baseline commit.
"""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[4]
EMB = 'apps/flutter/app/lib/ui/common/contributions/EmbeddedContributionDialog.dart'
MENU = 'apps/flutter/app/lib/ui/features/chat/components/MessageContextMenu.dart'
SCREEN = 'apps/flutter/app/lib/ui/features/packages/screens/ToolPkgUiLauncherScreen.dart'


def read(rel: str, ref: str | None) -> str:
    if ref:
        return subprocess.check_output(['git', 'show', f'{ref}:{rel}'], cwd=ROOT, text=True)
    return (ROOT / rel).read_text()


def run(ref: str | None = None) -> None:
    for rel in (EMB, MENU):
        text = read(rel, ref)
        assert '.catchError((Object _) {})' not in text, (
            f'{rel}: switchChat failure must never be swallowed by empty catchError'
        )
        switch_idx = text.index('switchChat(chatId: targetChatId)')
        before = text[max(0, switch_idx - 120):switch_idx]
        assert 'await ' in before and '.pop(' not in before, (
            f'{rel}: switchChat must be awaited before closing the dialog'
        )
        window = text[switch_idx:switch_idx + 600]
        assert '切换会话失败：$error' in window, (
            f'{rel}: switchChat failure must show a user-visible error message'
        )
        pop_after = text.index('Navigator.of(dialogContext).pop()', switch_idx)
        assert switch_idx < pop_after, f'{rel}: dialog must only close after switchChat succeeds'

    emb_full = read(EMB, ref)
    assert 'ScaffoldMessenger(' in emb_full and 'key: dialogScaffoldMessengerKey' in emb_full and 'key: localDialogMessengerKey' in read(MENU, ref) and 'localDialogMessengerKey.currentState' in read(MENU, ref), (
        'fullscreen Dialog must wrap its own local ScaffoldMessenger so SnackBars render above the overlay'
    )
    screen = read(SCREEN, ref)
    assert 'bool shouldClearReloadFlags(int slotGeneration, int currentGeneration)' in screen
    assert 'slotGeneration == currentGeneration;' in screen
    fin = screen.index('      } finally {')
    # find the reload finally block
    assert 'shouldClearReloadFlags(generation, _reloadGeneration)' in screen[fin:fin + 1200], (
        'reload finally must not clear flags for a newer queued reload generation'
    )


if __name__ == '__main__':
    ref = sys.argv[1] if len(sys.argv) > 1 else None
    run(ref)
    print(f'PASS ToolPkg UI reload and chat switch contracts for {ref or "WORKTREE"}')
