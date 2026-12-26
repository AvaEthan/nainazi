// ignore_for_file: file_names
import 'package:flutter/material.dart';

/// Block kinds recognised in structured release notes produced by
/// `tools/build_scripts/release_notes.py` (and legacy plain-text bodies).
enum ReleaseNoteBlockKind { heading, subheading, bullet, paragraph, detailsStart, detailsEnd }

class ReleaseNoteBlock {
  const ReleaseNoteBlock(this.kind, this.text, {this.sha});

  final ReleaseNoteBlockKind kind;
  final String text;
  final String? sha;
}

String _stripResidualTags(String input) =>
    input.replaceAll(RegExp(r'</?(?:br|p|div|span|b|i|em|strong|details|summary)(?:\s[^>]*)?>'), '').trim();

/// Parses Markdown-ish release notes into native Flutter blocks so the update
/// dialog never shows raw `###`, backticks, or literal `<details>` tags.
List<ReleaseNoteBlock> parseReleaseNoteBlocks(String raw) {
  final blocks = <ReleaseNoteBlock>[];
  final lines = raw
      .replaceAll('\r\n', '\n')
      .split('\n')
      .map((line) => line.trim())
      .where((line) => line.isNotEmpty)
      .toList();
  final shaSuffix = RegExp(r'（`?([0-9a-fA-F]{7,40})`?）\s*$');
  for (var index = 0; index < lines.length; index++) {
    final t = lines[index];
    if (t.startsWith('<details')) {
      blocks.add(const ReleaseNoteBlock(ReleaseNoteBlockKind.detailsStart, ''));
      continue;
    }
    if (t.startsWith('</details')) {
      blocks.add(const ReleaseNoteBlock(ReleaseNoteBlockKind.detailsEnd, ''));
      continue;
    }
    if (t.startsWith('<summary>')) {
      final label = _stripResidualTags(t
          .replaceAll(RegExp(r'^<summary>'), '')
          .replaceAll(RegExp(r'</summary>$'), '').replaceAll('`', ''));
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.heading, label));
      continue;
    }
    if (t.startsWith('### ')) {
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.subheading, _stripResidualTags(t.substring(4)).replaceAll('`', '')));
      continue;
    }
    if (t.startsWith('## ')) {
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.heading, _stripResidualTags(t.substring(3)).replaceAll('`', '')));
      continue;
    }
    if (t.startsWith('# ')) {
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.heading, _stripResidualTags(t.substring(2)).replaceAll('`', '')));
      continue;
    }
    if (t.startsWith('- ')) {
      var item = t.substring(2).trim();
      String? sha;
      final m = shaSuffix.firstMatch(item);
      if (m != null) {
        sha = m.group(1);
        item = item.substring(0, m.start).trim();
      }
      item = _stripResidualTags(item.replaceAll('`', ''));
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.bullet, item, sha: sha));
      continue;
    }
    if (t.startsWith('对比上一版本 ')) {
      continue;
    }
    if (t.startsWith('本次更新') && t.length <= 28) {
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.heading, _stripResidualTags(t)));
      continue;
    }
    if (!t.startsWith('<') &&
        !t.contains('：') &&
        !t.contains(':') &&
        !t.contains('http') &&
        t.length <= 24 &&
        index + 1 < lines.length &&
        lines[index + 1].startsWith('- ')) {
      blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.subheading, _stripResidualTags(t).replaceAll('`', '')));
      continue;
    }
    blocks.add(ReleaseNoteBlock(ReleaseNoteBlockKind.paragraph, _stripResidualTags(t).replaceAll('`', '')));
  }
  return blocks;
}

/// Structured changelog renderer shared by the update prompt and dialog.
class ReleaseNotesView extends StatelessWidget {
  const ReleaseNotesView({
    super.key,
    required this.notes,
    this.scrollable = true,
    this.maxHeight = 200,
  });

  final String notes;
  final bool scrollable;
  final double maxHeight;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    final blocks = parseReleaseNoteBlocks(notes);
    final content = <Widget>[];
    var i = 0;
    while (i < blocks.length) {
      final b = blocks[i];
      if (b.kind == ReleaseNoteBlockKind.detailsStart) {
        var j = i + 1;
        String summary = '版本与构建信息（点击展开）';
        if (j < blocks.length && blocks[j].kind == ReleaseNoteBlockKind.heading) {
          summary = blocks[j].text;
          j++;
        }
        final inner = <ReleaseNoteBlock>[];
        while (j < blocks.length && blocks[j].kind != ReleaseNoteBlockKind.detailsEnd) {
          inner.add(blocks[j]);
          j++;
        }
        i = j < blocks.length ? j + 1 : j;
        content.add(
          Padding(
            padding: const EdgeInsets.only(top: 6, bottom: 4),
            child: Theme(
              data: theme.copyWith(dividerColor: Colors.transparent),
              child: ExpansionTile(
                tilePadding: const EdgeInsets.symmetric(horizontal: 10, vertical: 0),
                childrenPadding: const EdgeInsets.fromLTRB(12, 0, 12, 10),
                shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(10)),
                collapsedBackgroundColor: colors.surfaceContainerHigh.withValues(alpha: 0.6),
                backgroundColor: colors.surfaceContainerHigh.withValues(alpha: 0.6),
                leading: Icon(Icons.info_outline_rounded, size: 18, color: colors.onSurfaceVariant),
                title: Text(summary, style: theme.textTheme.bodySmall?.copyWith(fontWeight: FontWeight.w600)),
                children: [_buildInlineList(context, inner, compact: true)],
              ),
            ),
          ),
        );
        continue;
      }
      if (b.kind == ReleaseNoteBlockKind.subheading) {
        content.add(
          Padding(
            padding: EdgeInsets.only(top: content.isEmpty ? 0 : 12, bottom: 6),
            child: Row(
              children: [
                Container(
                  width: 3,
                  height: 14,
                  decoration: BoxDecoration(
                    color: colors.primary,
                    borderRadius: BorderRadius.circular(2),
                  ),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: SelectableText(
                    b.text,
                    style: theme.textTheme.titleSmall?.copyWith(
                      fontWeight: FontWeight.bold,
                      color: colors.onSurface,
                    ),
                  ),
                ),
              ],
            ),
          ),
        );
      } else if (b.kind == ReleaseNoteBlockKind.bullet) {
        content.add(_BulletRow(block: b));
      } else if (b.kind == ReleaseNoteBlockKind.heading) {
        // Top-level section title is already rendered by the dialog's l10n label.
        if (content.isNotEmpty) {
          content.add(Padding(
            padding: const EdgeInsets.only(top: 8, bottom: 4),
            child: Text(b.text, style: theme.textTheme.titleSmall?.copyWith(fontWeight: FontWeight.bold)),
          ));
        }
      } else {
        content.add(
          Padding(
            padding: const EdgeInsets.only(bottom: 4),
            child: SelectableText(
              b.text,
              style: theme.textTheme.bodySmall?.copyWith(color: colors.onSurfaceVariant, height: 1.45),
            ),
          ),
        );
      }
      i++;
    }

    final column = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: content,
    );
    if (!scrollable) return column;
    return ConstrainedBox(
      constraints: BoxConstraints(maxHeight: maxHeight),
      child: SingleChildScrollView(primary: false, child: column),
    );
  }

  Widget _buildInlineList(BuildContext context, List<ReleaseNoteBlock> items, {bool compact = false}) {
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      mainAxisSize: MainAxisSize.min,
      children: [
        for (final b in items)
          b.kind == ReleaseNoteBlockKind.bullet
              ? _BulletRow(block: b, compact: true)
              : Padding(
                  padding: const EdgeInsets.only(bottom: 4),
                  child: SelectableText(
                    b.text,
                    style: Theme.of(context).textTheme.bodySmall?.copyWith(
                      color: Theme.of(context).colorScheme.onSurfaceVariant,
                    ),
                  ),
                ),
      ],
    );
  }
}

class _BulletRow extends StatelessWidget {
  const _BulletRow({required this.block, this.compact = false});
  final ReleaseNoteBlock block;
  final bool compact;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    final colors = theme.colorScheme;
    return Padding(
      padding: EdgeInsets.only(bottom: compact ? 5 : 8, left: compact ? 0 : 2),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 6, right: 8),
            child: Container(
              width: 5,
              height: 5,
              decoration: BoxDecoration(color: colors.primary, shape: BoxShape.circle),
            ),
          ),
          Expanded(
            child: SelectableText(
              block.text,
              style: (compact ? theme.textTheme.bodySmall : theme.textTheme.bodyMedium)?.copyWith(height: 1.42),
            ),
          ),
          if (block.sha != null) ...[
            const SizedBox(width: 6),
            Container(
              margin: const EdgeInsets.only(top: 2),
              padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
              decoration: BoxDecoration(
                color: colors.surfaceContainerHighest,
                borderRadius: BorderRadius.circular(5),
              ),
              child: Text(
                block.sha!,
                style: theme.textTheme.labelSmall?.copyWith(
                  fontFamily: 'monospace',
                  color: colors.onSurfaceVariant,
                  fontSize: 10,
                ),
              ),
            ),
          ],
        ],
      ),
    );
  }
}
