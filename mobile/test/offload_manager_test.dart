import 'package:flutter_test/flutter_test.dart';
import 'package:mocambo_mobile/config/app_config.dart';
import 'package:mocambo_mobile/models/media_item.dart';
import 'package:mocambo_mobile/services/api_client.dart';
import 'package:mocambo_mobile/services/offload_manager.dart';

class MockApiClient extends ApiClient {
  final Set<String> existingHashes;

  MockApiClient({required this.existingHashes})
      : super(config: const AppConfig(serverUrl: 'http://mock:8080'));

  @override
  Future<bool> checkFileExists(String sha256) async {
    return existingHashes.contains(sha256);
  }
}

void main() {
  group('OffloadManager remoção automática 90 dias (ADR-007)', () {
    const config = AppConfig(
      serverUrl: 'http://mock:8080',
      retentionDays: 90,
    );

    test('mídia com menos de 90 dias não deve ser removida', () async {
      final now = DateTime(2026, 10, 16, 12, 0);
      final recentItem = MediaItem(
        id: '1',
        filePath: '/tmp/recent.jpg',
        fileName: 'recent.jpg',
        fileSize: 1024,
        createdAt: now.subtract(const Duration(days: 15)),
        sha256: 'hash_recent',
      );

      final mockApi = MockApiClient(existingHashes: {'hash_recent'});
      final manager = OffloadManager(config: config, apiClient: mockApi);

      bool fileDeleted = false;
      final result = await manager.processOffload(
        [recentItem],
        referenceTime: now,
        fileDeleter: (_) {
          fileDeleted = true;
          return true;
        },
      );

      expect(result.eligibleCount, 0);
      expect(result.offloadedCount, 0);
      expect(result.skippedCount, 1);
      expect(fileDeleted, false);
      expect(recentItem.syncStatus, SyncStatus.pending);
    });

    test('mídia com 90 dias ou mais DEVE ser removida se confirmada no servidor', () async {
      final now = DateTime(2026, 10, 16, 12, 0);
      final oldItem = MediaItem(
        id: '2',
        filePath: '/tmp/old.jpg',
        fileName: 'old.jpg',
        fileSize: 2048,
        createdAt: now.subtract(const Duration(days: 91)),
        sha256: 'hash_old_synced',
      );

      final mockApi = MockApiClient(existingHashes: {'hash_old_synced'});
      final manager = OffloadManager(config: config, apiClient: mockApi);

      bool fileDeleted = false;
      final result = await manager.processOffload(
        [oldItem],
        referenceTime: now,
        fileDeleter: (_) {
          fileDeleted = true;
          return true;
        },
      );

      expect(result.eligibleCount, 1);
      expect(result.offloadedCount, 1);
      expect(result.skippedCount, 0);
      expect(fileDeleted, true);
      expect(oldItem.syncStatus, SyncStatus.offloaded);
    });

    test('vencida NÃO deve ser removida sem confirmação no servidor, com motivo', () async {
      final now = DateTime(2026, 10, 16, 12, 0);
      final unconfirmedItem = MediaItem(
        id: '3',
        filePath: '/tmp/not_synced.jpg',
        fileName: 'not_synced.jpg',
        fileSize: 2048,
        createdAt: now.subtract(const Duration(days: 120)),
        sha256: 'hash_not_on_server',
      );

      final mockApi = MockApiClient(existingHashes: {});
      final manager = OffloadManager(config: config, apiClient: mockApi);

      bool fileDeleted = false;
      final result = await manager.processOffload(
        [unconfirmedItem],
        referenceTime: now,
        fileDeleter: (_) {
          fileDeleted = true;
          return true;
        },
      );

      expect(result.eligibleCount, 1);
      expect(result.offloadedCount, 0);
      expect(result.skippedCount, 1);
      expect(fileDeleted, false);
      expect(unconfirmedItem.syncStatus, SyncStatus.pending);
      expect(result.decisions.single.reason,
          KeepReason.notConfirmedOnServer);
    });

    test('pasta fixada nunca entra, mesmo vencida e confirmada', () async {
      final now = DateTime(2026, 10, 16, 12, 0);
      final pinnedItem = MediaItem(
        id: '4',
        filePath: '/tmp/base.jpg',
        fileName: 'base.jpg',
        fileSize: 2048,
        createdAt: now.subtract(const Duration(days: 365)),
        sha256: 'hash_base',
        originalRelativePath: 'Drive/Base/base.jpg',
      );
      final mockApi = MockApiClient(existingHashes: {'hash_base'});
      final manager = OffloadManager(
        config: config,
        apiClient: mockApi,
        pinnedFolders: const ['Drive/Base'],
      );
      bool fileDeleted = false;
      final result = await manager.processOffload(
        [pinnedItem],
        referenceTime: now,
        fileDeleter: (_) {
          fileDeleted = true;
          return true;
        },
      );
      expect(result.offloadedCount, 0);
      expect(fileDeleted, false);
      expect(result.decisions.single.reason, KeepReason.pinnedFolder);
    });

    test('favorito nunca é removido, mesmo vencido e confirmado', () async {
      final now = DateTime(2026, 10, 16, 12, 0);
      final favItem = MediaItem(
        id: '5',
        filePath: '/tmp/fav.jpg',
        fileName: 'fav.jpg',
        fileSize: 2048,
        createdAt: now.subtract(const Duration(days: 365)),
        sha256: 'hash_fav',
        favorite: true,
      );
      final mockApi = MockApiClient(existingHashes: {'hash_fav'});
      final manager = OffloadManager(config: config, apiClient: mockApi);
      bool fileDeleted = false;
      final result = await manager.processOffload(
        [favItem],
        referenceTime: now,
        fileDeleter: (_) {
          fileDeleted = true;
          return true;
        },
      );
      expect(result.offloadedCount, 0);
      expect(fileDeleted, false);
      expect(result.decisions.single.reason, KeepReason.favorite);
    });
  });
}
