import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:mocambo_mobile/config/app_config.dart';
import 'package:mocambo_mobile/models/media_item.dart';
import 'package:mocambo_mobile/services/api_client.dart';
import 'package:mocambo_mobile/services/media_scanner.dart';
import 'package:mocambo_mobile/services/webdav_sync.dart';

/// Prova ponta-a-ponta do #97: scanner, fila e sync REAIS do app
/// falando HTTP com um servidor Mocambo de verdade (instância
/// local com o espaço vazio). Sem `MOCAMBO_E2E_BASE_URL` o teste
/// se declara pulado — quem roda a prova é o harness
/// `scripts/e2e-sync-local.sh`, que sobe o servidor antes.
///
/// Critério (Lumen, 2026-12-21): conserto de sync só está provado
/// com os itens pousados no servidor e conferidos por listagem e
/// por hash. Teste unitário sozinho não fecha o #97.
void main() {
  final baseUrl = Platform.environment['MOCAMBO_E2E_BASE_URL'] ?? '';
  final enabled = baseUrl.isNotEmpty;

  test(
    'fila sobe de verdade e os itens constam no servidor',
    () async {
      final config = AppConfig(serverUrl: baseUrl, username: 'e2e');
      final api = ApiClient(config: config);
      expect(await api.handshake(), isTrue,
          reason: 'o servidor local do harness deve responder /health');

      // Massa: três arquivos num diretório "Download" temporário,
      // com mtime em 2026-12-19 (a foto de ontem do relato).
      final dir = await Directory.systemTemp.createTemp('mocambo-e2e-media');
      addTearDown(() => dir.delete(recursive: true));
      final stamp = DateTime(2026, 12, 19, 15, 30);
      final names = ['foto-ontem.jpg', 'print.png', 'clip.mp4'];
      for (final name in names) {
        final f = File('${dir.path}/$name');
        await f.writeAsBytes(
          List<int>.generate(2048, (i) => (i * 7 + name.length) % 251),
        );
        await f.setLastModified(stamp);
      }

      const scanner = MediaScanner();
      final items = await scanner.scanDirectory(dir.path);
      expect(items, hasLength(3));
      expect(
        items.every((i) => i.syncStatus == SyncStatus.pending),
        isTrue,
      );

      final sync = WebDavSyncService(config: config);
      final progress = <int>[];
      final result = await sync.syncPendingMedia(
        items,
        onProgress: (current, total) => progress.add(current),
      );

      expect(result.failedUploads, 0,
          reason: 'nenhum item pode falhar contra o servidor vazio: '
              'sem MKCOL o PUT cai em 409 (causa-raiz do #97)');
      expect(result.successfulUploads, 3);
      expect(items.every((i) => i.syncStatus == SyncStatus.synced), isTrue);
      expect(progress, [1, 2, 3]);

      // Conferência NO SERVIDOR: hash conhecido e arquivo listado.
      for (final item in items) {
        expect(await api.checkHash(item.sha256), isTrue,
            reason: '${item.fileName} tem que constar no servidor por hash');
      }
      final listResponse = await http.get(
        Uri.parse('$baseUrl/api/files?path=/Timeline/2026/12'),
      );
      expect(listResponse.statusCode, 200);
      final listed = (jsonDecode(listResponse.body) as List<dynamic>)
          .map((e) => (e as Map<String, dynamic>)['name'] as String)
          .toSet();
      expect(listed, containsAll(names),
          reason: 'os três arquivos têm que aparecer na listagem do servidor');
    },
    skip: enabled
        ? false
        : 'defina MOCAMBO_E2E_BASE_URL — rode scripts/e2e-sync-local.sh',
    timeout: const Timeout(Duration(minutes: 3)),
  );
}
