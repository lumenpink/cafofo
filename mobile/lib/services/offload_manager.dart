import 'dart:io';
import '../config/app_config.dart';
import '../models/media_item.dart';
import 'api_client.dart';
import 'selective_sync.dart';

/// Por que um arquivo continua no dispositivo (ADR-007, #65).
/// É o motivo registrado para a lista de auditoria do #68.
enum KeepReason {
  favorite,
  tooRecent,
  pinnedFolder,
  pendingChange,
  notConfirmedOnServer,
}

extension KeepReasonName on KeepReason {
  String get wireName => switch (this) {
        KeepReason.favorite => 'favorite',
        KeepReason.tooRecent => 'too_recent',
        KeepReason.pinnedFolder => 'pinned_folder',
        KeepReason.pendingChange => 'pending_change',
        KeepReason.notConfirmedOnServer => 'not_confirmed_on_server',
      };
}

class OffloadDecision {
  final String path;
  final bool remove;

  /// Null quando remove; motivo registrado quando mantém.
  final KeepReason? reason;

  const OffloadDecision({required this.path, required this.remove, this.reason});
}

class OffloadResult {
  final int totalEvaluated;
  final int eligibleCount;
  final int offloadedCount;
  final int skippedCount;

  /// Decisão por arquivo avaliado, com o motivo de quem ficou.
  final List<OffloadDecision> decisions;

  const OffloadResult({
    required this.totalEvaluated,
    required this.eligibleCount,
    required this.offloadedCount,
    required this.skippedCount,
    this.decisions = const [],
  });
}

class OffloadManager {
  final AppConfig config;
  final ApiClient apiClient;

  /// Pastas fixadas deste dispositivo (ADR-006/#59): cópia integral
  /// local, nunca entram na remoção automática.
  final List<String> pinnedFolders;

  OffloadManager({
    required this.config,
    required this.apiClient,
    this.pinnedFolders = const [],
  });

  String _relPath(MediaItem item) =>
      item.originalRelativePath.isNotEmpty
          ? item.originalRelativePath
          : item.fileName;

  /// Remoção automática (ADR-007, #65): prazo padrão de 90 dias,
  /// configurável por dispositivo (`config.retentionDays`).
  ///
  /// Guardas, nesta ordem: pasta fixada nunca entra; dentro do
  /// prazo nem consulta o servidor; vencido só apaga após
  /// verificação prévia de existência+integridade via
  /// HEAD /api/files/check/{hash} retornando 200. Sem confirmação,
  /// não apaga, registra `notConfirmedOnServer` e tenta de novo no
  /// próximo ciclo.
  Future<OffloadResult> processOffload(
    List<MediaItem> items, {
    DateTime? referenceTime,
    bool Function(String path)? fileDeleter,
  }) async {
    final now = referenceTime ?? DateTime.now();
    int eligible = 0;
    int offloaded = 0;
    int skipped = 0;
    final decisions = <OffloadDecision>[];

    for (final item in items) {
      if (item.syncStatus == SyncStatus.offloaded) {
        continue;
      }
      final relPath = _relPath(item);

      void keep(KeepReason reason) {
        skipped++;
        decisions
            .add(OffloadDecision(path: relPath, remove: false, reason: reason));
      }

      // Guarda 0: favorito mantém indefinidamente (ADR-007, #66).
      if (item.favorite) {
        keep(KeepReason.favorite);
        continue;
      }

      // Guarda 1: pasta fixada é cópia integral, não cache.
      if (isPinned(relPath, pinnedFolders)) {
        keep(KeepReason.pinnedFolder);
        continue;
      }

      // Guarda 2: prazo (padrão 90 dias, configurável por dispositivo).
      if (!item.isEligibleForOffload(
        retentionDays: config.retentionDays,
        referenceTime: now,
      )) {
        keep(KeepReason.tooRecent);
        continue;
      }

      eligible++;

      // Guarda 3: verificação prévia obrigatória no servidor.
      final existsOnServer = await apiClient.checkFileExists(item.sha256);
      if (!existsOnServer) {
        keep(KeepReason.notConfirmedOnServer);
        continue;
      }

      bool deleted = false;
      if (fileDeleter != null) {
        deleted = fileDeleter(item.filePath);
      } else {
        final file = File(item.filePath);
        if (file.existsSync()) {
          try {
            file.deleteSync();
            deleted = true;
          } catch (_) {
            deleted = false;
          }
        } else {
          deleted = true;
        }
      }

      if (deleted) {
        item.syncStatus = SyncStatus.offloaded;
        offloaded++;
        decisions.add(OffloadDecision(path: relPath, remove: true));
      } else {
        keep(KeepReason.notConfirmedOnServer);
      }
    }

    return OffloadResult(
      totalEvaluated: items.length,
      eligibleCount: eligible,
      offloadedCount: offloaded,
      skippedCount: skipped,
      decisions: decisions,
    );
  }
}
