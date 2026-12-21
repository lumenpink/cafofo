import 'dart:convert';
import 'dart:io';

import '../models/media_item.dart';

/// Persistência da fila de sincronização (#97): a fila vive em
/// `sync_queue.json`, ao lado do `config.json`, e é salva a cada
/// mudança de status. Matar o app — inclusive o Android matar o
/// processo — não perde a fila: na abertura ela é recarregada de
/// onde estava e a varredura nova entra por merge, sem rebaixar
/// status de item já conhecido.
class SyncQueueStore {
  final String filePath;

  const SyncQueueStore({required this.filePath});

  Future<void> save(List<MediaItem> items) async {
    final file = File(filePath);
    await file.parent.create(recursive: true);
    final payload = jsonEncode(items.map((i) => i.toJson()).toList());
    // Escrita atômica simples: temporário + rename, pra um kill
    // no meio da escrita não corromper a fila inteira.
    final tmp = File('$filePath.tmp');
    await tmp.writeAsString(payload);
    await tmp.rename(filePath);
  }

  Future<List<MediaItem>> load() async {
    final file = File(filePath);
    if (!await file.exists()) return [];
    try {
      final data = jsonDecode(await file.readAsString()) as List<dynamic>;
      return data
          .map((e) => MediaItem.fromJson(e as Map<String, dynamic>))
          .toList();
    } catch (_) {
      // Fila ilegível não pode travar a abertura: começa vazia e
      // a varredura reconstrói os pendentes do zero.
      return [];
    }
  }

  /// Merge da varredura nova sobre a fila persistida, por hash
  /// (id do item). Item já conhecido MANTÉM status, erro e
  /// favorito persistidos — a varredura sempre nasce com tudo
  /// `pending`, e substituir o item guardado pelo varrido era o
  /// defeito 3 do #97 (sincronizado voltava pra pendente e a
  /// fila "sumia"). Item novo entra como pendente; item
  /// persistido que não aparece mais na varredura saiu do
  /// aparelho e sai da fila.
  static List<MediaItem> mergeScanned({
    required List<MediaItem> persisted,
    required List<MediaItem> scanned,
  }) {
    final byId = {for (final item in persisted) item.id: item};
    final merged = <MediaItem>[];
    for (final fresh in scanned) {
      final known = byId[fresh.id];
      if (known != null) {
        fresh.syncStatus = known.syncStatus;
        fresh.lastError = known.lastError;
        fresh.favorite = known.favorite;
      }
      merged.add(fresh);
    }
    merged.sort((a, b) => b.createdAt.compareTo(a.createdAt));
    return merged;
  }
}
