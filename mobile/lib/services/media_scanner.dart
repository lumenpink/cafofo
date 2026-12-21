import 'dart:io';
import 'package:crypto/crypto.dart';
import 'package:path/path.dart' as p;
import '../models/media_item.dart';

class MediaScanner {
  static const Set<String> supportedExtensions = {
    '.jpg',
    '.jpeg',
    '.png',
    '.webp',
    '.gif',
    '.mp4',
    '.mov',
    '.mkv',
  };

  const MediaScanner();

  /// Detecta a procedência/pasta de origem a partir do caminho do arquivo.
  static String detectSource(String fullPath) {
    final lower = fullPath.toLowerCase();
    if (lower.contains('whatsapp') || lower.contains('com.whatsapp')) {
      return 'WhatsApp';
    } else if (lower.contains('camera') ||
        lower.contains('dcim') ||
        lower.contains('100andro')) {
      return 'Camera';
    } else if (lower.contains('screenshot')) {
      return 'Screenshots';
    } else if (lower.contains('telegram')) {
      return 'Telegram';
    } else if (lower.contains('download')) {
      return 'Download';
    } else if (lower.contains('instagram')) {
      return 'Instagram';
    }
    return 'Outros';
  }

  /// Varre os diretórios candidatos que existirem e junta os
  /// itens. Pensada pra rodar inteira num isolate separado
  /// (`Isolate.run` no main): é trabalho pesado de IO + hash e
  /// NÃO pode rodar na thread de UI (#97, sintoma do ANR).
  Future<List<MediaItem>> scanAll(List<String> directoryPaths) async {
    final all = <MediaItem>[];
    for (final dirPath in directoryPaths) {
      try {
        final dir = Directory(dirPath);
        if (!await dir.exists()) continue;
        all.addAll(await scanDirectory(dirPath));
      } catch (_) {
        // Diretório inacessível não derruba a varredura inteira.
      }
    }
    all.sort((a, b) => b.createdAt.compareTo(a.createdAt));
    return all;
  }

  /// Varre um diretório do dispositivo por fotos e vídeos compatíveis.
  Future<List<MediaItem>> scanDirectory(
    String directoryPath, {
    bool recursive = false,
  }) async {
    final dir = Directory(directoryPath);
    if (!await dir.exists()) {
      return [];
    }

    final items = <MediaItem>[];

    await for (final entity
        in dir.list(recursive: recursive, followLinks: false)) {
      if (entity is! File) continue;

      final ext = p.extension(entity.path).toLowerCase();
      if (!supportedExtensions.contains(ext)) continue;

      try {
        final stat = await entity.stat();
        // Hash por stream (#97): o arquivo inteiro em memória pra
        // hashear custava RAM proporcional ao maior vídeo e
        // segundos de CPU; o digest sai do fluxo de leitura.
        final digest = await sha256.bind(entity.openRead()).single;
        final hash = digest.toString();
        final name = p.basename(entity.path);
        final source = detectSource(entity.path);
        final relPath = p.relative(entity.path, from: directoryPath);

        items.add(
          MediaItem(
            id: hash,
            filePath: entity.path,
            fileName: name,
            fileSize: stat.size,
            createdAt: stat.modified,
            sha256: hash,
            source: source,
            originalRelativePath: relPath,
            syncStatus: SyncStatus.pending,
          ),
        );
      } catch (_) {
        // Ignora arquivos bloqueados ou corrompidos
      }
    }

    // Ordena do mais recente para o mais antigo
    items.sort((a, b) => b.createdAt.compareTo(a.createdAt));
    return items;
  }
}
