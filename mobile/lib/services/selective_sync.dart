import 'dart:convert';
import 'dart:io';

/// Sync seletivo (ADR-006, mocambo#59): espelho Dart do contrato de
/// `src/sync.rs`. Pasta fixada tem cópia integral local; o resto baixa
/// sob demanda. A fila offline persiste em JSON e sobrevive a dias sem
/// conexão. A fiação na UI (escolher pastas, baixar integrais) é fatia
/// seguinte; contrato e fila já ficam estáveis aqui.
class PendingChange {
  PendingChange({
    required this.op,
    required this.path,
    this.baseSha256,
    required this.declaredMtime,
    required this.queuedAt,
  });

  /// 'upsert' ou 'delete'.
  final String op;
  final String path;

  /// Hash que o servidor tinha quando a edição offline começou.
  final String? baseSha256;

  /// Horário de edição declarado pelo dispositivo (ms desde epoch).
  final int declaredMtime;
  final int queuedAt;

  Map<String, dynamic> toJson() => {
        'op': op,
        'path': path,
        'base_sha256': baseSha256,
        'declared_mtime': declaredMtime,
        'queued_at': queuedAt,
      };

  factory PendingChange.fromJson(Map<String, dynamic> json) => PendingChange(
        op: json['op'] as String,
        path: json['path'] as String,
        baseSha256: json['base_sha256'] as String?,
        declaredMtime: json['declared_mtime'] as int,
        queuedAt: json['queued_at'] as int,
      );
}

String? normalizeRelPath(String path) {
  final clean = path.trim().replaceAll(RegExp(r'^/+|/+$'), '');
  if (clean.isEmpty) return null;
  final parts = clean.split('/');
  if (parts.any((p) => p.isEmpty || p == '.' || p == '..')) return null;
  return parts.join('/');
}

/// Prefixo por componente: `Drive/Base2` não é fixada por `Drive/Base`.
bool isPinned(String path, List<String> pins) {
  final normalized = normalizeRelPath(path);
  if (normalized == null) return false;
  return pins.any((pin) {
    final p = normalizeRelPath(pin);
    return p != null && (normalized == p || normalized.startsWith('$p/'));
  });
}

class OfflineQueue {
  OfflineQueue(this.file);

  final File file;
  final List<PendingChange> pending = [];

  Future<void> load() async {
    pending.clear();
    if (!await file.exists()) return;
    final decoded = jsonDecode(await file.readAsString());
    for (final item in (decoded['pending'] as List? ?? [])) {
      pending.add(PendingChange.fromJson(item as Map<String, dynamic>));
    }
  }

  Future<void> save() async {
    await file.parent.create(recursive: true);
    final tmp = File('${file.path}.tmp');
    await tmp.writeAsString(
      jsonEncode({'pending': pending.map((c) => c.toJson()).toList()}),
    );
    await tmp.rename(file.path);
  }

  /// Coalesce por caminho preservando o `baseSha256` original;
  /// criar e apagar offline sem base cancela.
  void enqueue(PendingChange change) {
    final path = normalizeRelPath(change.path);
    if (path == null) return;
    final index = pending.indexWhere((c) => c.path == path);
    var base = change.baseSha256;
    if (index >= 0) {
      final old = pending.removeAt(index);
      if (change.op == 'delete' && old.baseSha256 == null) return;
      base = old.baseSha256 ?? base;
    }
    pending.add(PendingChange(
      op: change.op,
      path: path,
      baseSha256: base,
      declaredMtime: change.declaredMtime,
      queuedAt: change.queuedAt,
    ));
  }

  void remove(String path) => pending.removeWhere((c) => c.path == path);
}

/// Apagar em todos (#67): caminhos locais que têm tombstone devem
/// ser apagados do dispositivo e nunca reenviados — é o que impede
/// dispositivo offline de ressuscitar arquivo apagado.
List<String> tombstoneDeletions(
    List<String> localPaths, List<String> tombstones) {
  final dead = tombstones.toSet();
  return localPaths.where(dead.contains).toList();
}
