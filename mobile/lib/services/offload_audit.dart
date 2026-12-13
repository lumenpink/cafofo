import '../models/media_item.dart';
import 'offload_manager.dart';
import 'selective_sync.dart';

/// Lista de auditoria do offload (ADR-007, #68): espelho Dart de
/// `audit_old_files` em `src/offload.rs`. Nada fica no dispositivo
/// sem razão registrada ou ação dela.
enum AuditAction {
  removeRestriction,
  deleteDirectly,
  syncAndDelete,
}

extension AuditActionLabel on AuditAction {
  String get label => switch (this) {
        AuditAction.removeRestriction => 'Remover restrição',
        AuditAction.deleteDirectly => 'Apagar deste aparelho',
        AuditAction.syncAndDelete => 'Sincronizar e apagar',
      };
}

extension KeepReasonLabel on KeepReason {
  String get label => switch (this) {
        KeepReason.favorite => 'Favorito: mantém indefinidamente',
        KeepReason.pinnedFolder => 'Pasta fixada: cópia integral local',
        KeepReason.pendingChange => 'Alteração pendente de sincronização',
        KeepReason.notConfirmedOnServer =>
          'Ainda não confirmado no servidor',
        KeepReason.tooRecent => 'Dentro do prazo',
      };
}

class AuditItem {
  final MediaItem item;
  final String path;
  final int ageDays;

  /// Null = elegível para remoção, só não rodou o ciclo.
  final KeepReason? reason;
  final List<AuditAction> actions;

  const AuditItem({
    required this.item,
    required this.path,
    required this.ageDays,
    required this.reason,
    required this.actions,
  });

  String get reasonLabel =>
      reason?.label ?? 'Elegível para remoção automática';
}

/// Arquivos com mais de [thresholdDays] ainda no dispositivo, do
/// mais antigo para o mais novo, com razão e ações.
List<AuditItem> auditOldFiles(
  List<MediaItem> items, {
  required int thresholdDays,
  List<String> pinnedFolders = const [],
  DateTime? referenceTime,
}) {
  final now = referenceTime ?? DateTime.now();
  final result = <AuditItem>[];
  for (final item in items) {
    if (item.syncStatus == SyncStatus.offloaded) continue;
    final ageDays = now.difference(item.createdAt).inDays;
    if (ageDays <= thresholdDays) continue;
    final path = item.originalRelativePath.isNotEmpty
        ? item.originalRelativePath
        : item.fileName;
    final pending = item.syncStatus == SyncStatus.pending;
    final confirmed = item.syncStatus == SyncStatus.synced;
    final KeepReason? reason;
    if (item.favorite) {
      reason = KeepReason.favorite;
    } else if (isPinned(path, pinnedFolders)) {
      reason = KeepReason.pinnedFolder;
    } else if (pending) {
      reason = KeepReason.pendingChange;
    } else if (!confirmed) {
      reason = KeepReason.notConfirmedOnServer;
    } else {
      reason = null;
    }
    final actions = switch (reason) {
      KeepReason.favorite || KeepReason.pinnedFolder => [
          AuditAction.removeRestriction,
          AuditAction.deleteDirectly,
        ],
      KeepReason.pendingChange || KeepReason.notConfirmedOnServer => [
          AuditAction.syncAndDelete,
          AuditAction.deleteDirectly,
        ],
      _ => [AuditAction.deleteDirectly],
    };
    result.add(AuditItem(
      item: item,
      path: path,
      ageDays: ageDays,
      reason: reason,
      actions: actions,
    ));
  }
  result.sort((a, b) => b.ageDays.compareTo(a.ageDays));
  return result;
}
