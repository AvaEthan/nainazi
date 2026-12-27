"""Contract test: Core extension catalog revisions must trigger code reload in open ToolPkg UI surfaces."""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[4]
MAIN = 'apps/flutter/app/lib/ui/main/screens/OperitMainScreen.dart'
SCREEN = 'apps/flutter/app/lib/ui/features/packages/screens/ToolPkgUiLauncherScreen.dart'

def run(ref=None):
    if ref:
        main_src = subprocess.check_output(['git', 'show', f'{ref}:{MAIN}'], cwd=ROOT, text=True)
        screen_src = subprocess.check_output(['git', 'show', f'{ref}:{SCREEN}'], cwd=ROOT, text=True)
    else:
        main_src = (ROOT / MAIN).read_text()
        screen_src = (ROOT / SCREEN).read_text()

    block_start = main_src.index('_coreCatalogRevisionSubscription = _clients.application')
    block_end = main_src.index('});', block_start)
    core_block = main_src[block_start:block_end]
    assert 'notifyCatalogChanged(reloadPluginCode: true)' in core_block, (
        f'Core revision stream must emit reloadPluginCode: true, got: {core_block.strip()}'
    )

    listen_idx = screen_src.index('ToolPkgCatalogChangeBus.listenChanges((change)')
    listen_block = screen_src[listen_idx:listen_idx + 350]
    assert 'change.reloadPluginCode' in listen_block and '_reloadDevelopmentPackage(forceCodeReload: true)' in listen_block

    reload_idx = screen_src.index('void _reloadDevelopmentPackage({bool forceCodeReload = false})')
    reload_block = screen_src[reload_idx:reload_idx + 3500]
    assert 'getToolPkgContainerRuntime' in reload_block and '_composeHasRendered = false' in reload_block

if __name__ == '__main__':
    ref = sys.argv[1] if len(sys.argv) > 1 else None
    run(ref)
    print(f'PASS all 3 contracts for {ref or "WORKTREE"}')
