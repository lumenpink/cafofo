import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:http/http.dart' as http;
import 'package:http/testing.dart' as http_testing;
import 'package:mocambo_mobile/config/app_config.dart';
import 'package:mocambo_mobile/models/media_item.dart';
import 'package:mocambo_mobile/services/webdav_sync.dart';

/// Servidor WebDAV falso, mas fiel à semântica que importa pro
/// #97: coleção-pai inexistente faz o PUT responder 409, igual ao
/// servidor real (provado contra a instância local em 2026-12-21).
/// O espaço nasce só com `Timeline/` — ano e mês não existem.
class FakeDavServer {
  final Set<String> collections = {'/dav', '/dav/Timeline'};
  final List<String> requests = [];
  final Map<String, int> putStatusByPath = {};

  http_testing.MockClient get client =>
      http_testing.MockClient((request) async {
        final path = request.url.path;
        requests.add('${request.method} $path');
        if (request.method == 'HEAD' && path.startsWith('/api/files/check/')) {
          return http.Response('', 404);
        }
        if (request.method == 'MKCOL') {
          if (collections.contains(path)) {
            return http.Response('coleção já existe', 405);
          }
          final parent = path.substring(0, path.lastIndexOf('/'));
          if (parent.isNotEmpty && !collections.contains(parent)) {
            return http.Response('pai inexistente', 409);
          }
          collections.add(path);
          return http.Response('', 201);
        }
        if (request.method == 'PUT') {
          final forced = putStatusByPath[path];
          if (forced != null) return http.Response('forçado', forced);
          final parent = path.substring(0, path.lastIndexOf('/'));
          if (!collections.contains(parent)) {
            return http.Response('coleção-pai inexistente', 409);
          }
          return http.Response('', 201);
        }
        return http.Response('não esperado: ${request.method} $path', 500);
      });
}

Future<MediaItem> fixtureItem(Directory dir) async {
  final file = File('${dir.path}/foto.jpg');
  await file.writeAsBytes(List<int>.generate(64, (i) => i));
  return MediaItem(
    id: 'hash-fixo',
    filePath: file.path,
    fileName: 'foto.jpg',
    fileSize: 64,
    createdAt: DateTime(2026, 12, 19),
    sha256: 'hash-fixo',
    source: 'Download',
    originalRelativePath: 'foto.jpg',
  );
}

void main() {
  const config = AppConfig(
    serverUrl: 'http://servidor.local',
    username: 'lumen',
    password: 'segredo',
  );

  test('upload garante as coleções-pai antes do PUT (sem MKCOL era 409)',
      () async {
    final dir = await Directory.systemTemp.createTemp('mocambo-sync-test');
    addTearDown(() => dir.delete(recursive: true));
    final server = FakeDavServer();
    final item = await fixtureItem(dir);
    final sync = WebDavSyncService(config: config, client: server.client);

    final ok = await sync.uploadMedia(item);

    expect(ok, isTrue,
        reason: 'sem MKCOL o PUT cai em 409 e nada pousa no servidor');
    expect(item.syncStatus, SyncStatus.synced);
    final putIndex = server.requests.indexWhere((r) => r.startsWith('PUT '));
    final mkcolIndexes = <int>[
      for (var i = 0; i < server.requests.length; i++)
        if (server.requests[i].startsWith('MKCOL ')) i,
    ];
    expect(mkcolIndexes, isNotEmpty,
        reason: 'o upload deve criar as coleções-pai via MKCOL');
    expect(mkcolIndexes.every((i) => i < putIndex), isTrue,
        reason: 'todo MKCOL vem antes do PUT');
    expect(
      server.requests,
      containsAllInOrder([
        'MKCOL /dav/Timeline/2026',
        'MKCOL /dav/Timeline/2026/12',
      ]),
    );
  });

  test('falha do PUT vira erro nomeado no item, nunca falha engolida',
      () async {
    final dir = await Directory.systemTemp.createTemp('mocambo-sync-test');
    addTearDown(() => dir.delete(recursive: true));
    final server = FakeDavServer();
    server.putStatusByPath['/dav/Timeline/2026/12/foto.jpg'] = 500;
    final item = await fixtureItem(dir);
    final sync = WebDavSyncService(config: config, client: server.client);

    final outcome = await sync.uploadMediaDetailed(item);

    expect(outcome.ok, isFalse);
    expect(outcome.error, 'ERR_DAV_PUT_500');
    expect(item.syncStatus, SyncStatus.failed);
    expect(item.lastError, 'ERR_DAV_PUT_500');
  });

  test('syncPendingMedia resume as falhas com motivo no resultado', () async {
    final dir = await Directory.systemTemp.createTemp('mocambo-sync-test');
    addTearDown(() => dir.delete(recursive: true));
    final server = FakeDavServer();
    server.putStatusByPath['/dav/Timeline/2026/12/foto.jpg'] = 503;
    final item = await fixtureItem(dir);
    final sync = WebDavSyncService(config: config, client: server.client);

    final result = await sync.syncPendingMedia([item]);

    expect(result.successfulUploads, 0);
    expect(result.failedUploads, 1);
    expect(result.failures, hasLength(1));
    expect(result.failures.single.error, 'ERR_DAV_PUT_503');
    expect(result.failures.single.item, same(item));
  });
}
