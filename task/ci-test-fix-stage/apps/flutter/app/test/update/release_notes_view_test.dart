import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/ui/features/update/ReleaseNotesView.dart';

void main() {
  test('parseReleaseNoteBlocks groups headings, bullets with sha badges and hides raw tags', () {
    const raw = '''## 本次更新详情（共 2 项变更）

### 🖥️ 终端与后台
- 修复 PTY 哨兵（`d853492`）
- 更新说明（含 `代码` 字样）

<details>
<summary>版本与构建信息（点击展开）</summary>

- 当前提交：`d853492`

</details>
''';
    final blocks = parseReleaseNoteBlocks(raw);
    expect(blocks[0].kind, ReleaseNoteBlockKind.heading);
    expect(blocks[1].kind, ReleaseNoteBlockKind.subheading);
    expect(blocks[1].text, '🖥️ 终端与后台');
    expect(blocks[2].kind, ReleaseNoteBlockKind.bullet);
    expect(blocks[2].text, '修复 PTY 哨兵');
    expect(blocks[2].sha, 'd853492');
    expect(blocks[3].sha, isNull);
    expect(blocks[3].text, isNot(contains('`')));
    final kinds = blocks.map((b) => b.kind).toList();
    expect(kinds, contains(ReleaseNoteBlockKind.detailsStart));
    expect(kinds, contains(ReleaseNoteBlockKind.detailsEnd));
    expect(blocks.any((b) => b.text.contains('<details') || b.text.contains('<summary>')), isFalse);
  });

  test('handles empty, legacy plain-text, unclosed details and embedded html without raw tags', () {
    expect(parseReleaseNoteBlocks(''), isEmpty);
    expect(parseReleaseNoteBlocks('   \n\n  '), isEmpty);

    final legacy = parseReleaseNoteBlocks('## 本次更新\n\n修复了某个问题。<br>第二行');
    expect(legacy.last.kind, ReleaseNoteBlockKind.paragraph);
    expect(legacy.last.text, isNot(contains('<br>')));

    final summaryHtml = parseReleaseNoteBlocks('<summary>构建信息<br>详情</summary>');
    expect(summaryHtml.first.text, '构建信息详情');
    final unclosed = parseReleaseNoteBlocks('<details>\n<summary>构建信息</summary>\n\n- Commit：abc1234\n');
    expect(unclosed[0].kind, ReleaseNoteBlockKind.detailsStart);
    expect(unclosed.any((b) => b.text.contains('<details')), isFalse);
    expect(unclosed.last.text, contains('abc1234'));
  });

  testWidgets('renders structured notes and folds metadata without showing <details>', (tester) async {
    await tester.pumpWidget(const MaterialApp(
      home: Scaffold(
        body: ReleaseNotesView(notes: '## 本次更新详情\n\n### 🐛 问题修复\n- 修复闪退（`abc1234`）\n\n<details>\n<summary>版本与构建信息（点击展开）</summary>\n\n- 当前提交：`abc1234`\n\n</details>'),
      ),
    ));
    await tester.pumpAndSettle();
    expect(find.text('修复闪退'), findsOneWidget);
    expect(find.text('abc1234'), findsOneWidget);
    expect(find.textContaining('<details>'), findsNothing);
    expect(find.text('版本与构建信息（点击展开）'), findsOneWidget);
  });

  test('plain-text headings without markdown symbols render as native subheadings', () {
    const plain = '''本次更新（共 2 项改进）
对比上一版本 2.0.0-rc.3.b2087.58

终端与后台
- 修复终端会话异常提前结束

问题修复
- 修复选择框卡顿

<details>
<summary>版本与构建信息（点击展开）</summary>

- 构建号：build 70

</details>
''';
    final blocks = parseReleaseNoteBlocks(plain);
    expect(blocks.where((b) => b.kind == ReleaseNoteBlockKind.subheading).map((b) => b.text),
        containsAll(<String>['终端与后台', '问题修复']));
    expect(blocks.any((b) => b.text.startsWith('##') || b.text.contains('`')), isFalse);
    expect(blocks.any((b) => b.text.startsWith('对比上一版本')), isFalse);
    final detailsIndex = blocks.indexWhere((b) => b.kind == ReleaseNoteBlockKind.detailsStart);
    expect(detailsIndex, greaterThan(0));
    final mainBullets = blocks
        .take(detailsIndex)
        .where((b) => b.kind == ReleaseNoteBlockKind.bullet)
        .toList();
    expect(mainBullets, hasLength(2));
    final detailBullets = blocks
        .skip(detailsIndex)
        .where((b) => b.kind == ReleaseNoteBlockKind.bullet)
        .map((b) => b.text);
    expect(detailBullets, contains('构建号：build 70'));
  });
  test('summary strips backticks and generic angle brackets are not mistaken for html', () {
    final s = parseReleaseNoteBlocks('<summary>构建 `v1` 信息</summary>');
    expect(s.first.text, '构建 v1 信息');
    final g = parseReleaseNoteBlocks('- 修复 `Map<String, dynamic>` 序列化问题');
    expect(g.first.text, contains('<String, dynamic>'));
  });
}
