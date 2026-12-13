import 'package:flutter_test/flutter_test.dart';
import 'package:mocambo_mobile/models/media_item.dart';
import 'package:mocambo_mobile/services/offload_audit.dart';
import 'package:mocambo_mobile/services/offload_manager.dart';

MediaItem item(String name, int ageDays, DateTime now,
    {bool favorite = false,
    SyncStatus status = SyncStatus.synced,
    String rel = ''}) {
  return MediaItem(
    id: name,
    filePath: '/tmp/$name',
    fileName: name,
    fileSize: 1,
    createdAt: now.subtract(Duration(days: ageDays)),
    sha256: 'hash-$name',
    originalRelativePath: rel,
    syncStatus: status,
    favorite: favorite,
  );
}

void main() {
  test('auditoria lista vencidos com razão e ações, mais antigo primeiro',
      () {
    final now = DateTime(2026, 12, 13);
    final items = [
      item('fav.jpg', 200, now, favorite: true),
      item('nota.md', 300, now, rel: 'Drive/Base/nota.md'),
      item('pendente.jpg', 150, now, status: SyncStatus.pending),
      item('elegivel.jpg', 100, now),
      item('nova.jpg', 10, now),
    ];
    final audit = auditOldFiles(items,
        thresholdDays: 90,
        pinnedFolders: const ['Drive/Base'],
        referenceTime: now);
    expect(audit.map((a) => a.item.fileName).toList(),
        ['nota.md', 'fav.jpg', 'pendente.jpg', 'elegivel.jpg']);
    expect(audit[0].reason, KeepReason.pinnedFolder);
    expect(audit[0].actions, contains(AuditAction.removeRestriction));
    expect(audit[1].reason, KeepReason.favorite);
    expect(audit[2].reason, KeepReason.pendingChange);
    expect(audit[2].actions, contains(AuditAction.syncAndDelete));
    expect(audit[3].reason, isNull);
    expect(audit[3].actions, [AuditAction.deleteDirectly]);
  });
}
