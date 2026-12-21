import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:mocambo_mobile/models/media_item.dart';
import 'package:mocambo_mobile/services/sync_queue_store.dart';

MediaItem item(String id, {SyncStatus status = SyncStatus.pending}) {
  return MediaItem(
    id: id,
    filePath: '/dcim/$id.jpg',
    fileName: '$id.jpg',
    fileSize: 10,
    createdAt: DateTime(2026, 12, 19),
    sha256: id,
    source: 'Camera',
    originalRelativePath: '$id.jpg',
    syncStatus: status,
  );
}

void main() {
  test('fila persiste e volta do disco com status e erro', () async {
    final dir = await Directory.systemTemp.createTemp('mocambo-queue-test');
    addTearDown(() => dir.delete(recursive: true));
    final store = SyncQueueStore(filePath: '${dir.path}/sync_queue.json');

    final falho = item('b', status: SyncStatus.failed)
      ..lastError = 'ERR_DAV_PUT_409';
    await store.save([item('a', status: SyncStatus.synced), falho]);

    final loaded = await store.load();
    expect(loaded, hasLength(2));
    final byId = {for (final i in loaded) i.id: i};
    expect(byId['a']!.syncStatus, SyncStatus.synced);
    expect(byId['b']!.syncStatus, SyncStatus.failed);
    expect(byId['b']!.lastError, 'ERR_DAV_PUT_409');
  });

  test('merge da varredura nunca rebaixa o status persistido', () {
    final persisted = [
      item('a', status: SyncStatus.synced),
      item('b', status: SyncStatus.failed)..lastError = 'ERR_REDE',
    ];
    // A varredura sempre nasce com tudo pendente (é o defeito 3 do
    // #97 quando o merge substituía o item guardado pelo varrido).
    final scanned = [item('a'), item('b'), item('c')];

    final merged = SyncQueueStore.mergeScanned(
      persisted: persisted,
      scanned: scanned,
    );

    final byId = {for (final i in merged) i.id: i};
    expect(byId['a']!.syncStatus, SyncStatus.synced,
        reason: 'sincronizado não volta pra pendente por re-varredura');
    expect(byId['b']!.syncStatus, SyncStatus.failed);
    expect(byId['b']!.lastError, 'ERR_REDE');
    expect(byId['c']!.syncStatus, SyncStatus.pending,
        reason: 'item novo da varredura entra como pendente');
  });
}
