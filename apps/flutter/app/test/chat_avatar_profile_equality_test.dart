import 'package:flutter_test/flutter_test.dart';
import 'package:operit2/ui/common/ChatAvatarScope.dart';

void main() {
  test('ChatAvatarProfile compares by value including framed URI sets', () {
    const a = ChatAvatarProfile(
      userName: 'u',
      userAvatarUri: 'file:///a.png',
      userFramed: true,
      framedAiAvatarUris: {'x', 'y'},
    );
    final b = ChatAvatarProfile(
      userName: 'u',
      userAvatarUri: 'file:///a.png',
      userFramed: true,
      framedAiAvatarUris: {'y', 'x'}.toSet(),
    );
    final c = ChatAvatarProfile(
      userName: 'u',
      userAvatarUri: 'file:///a.png',
      userFramed: true,
      framedAiAvatarUris: {'x', 'z'}.toSet(),
    );
    expect(a, equals(b));
    expect(a.hashCode, equals(b.hashCode));
    expect(a, isNot(equals(c)));
  });
}
