import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'package:http/http.dart' as http;
import '../config/app_config.dart';
import '../models/media_item.dart';
import 'api_client.dart';

/// Resultado de uma tentativa de envio, com o motivo nomeado da
/// falha (#97: falha engolida é defeito — o item carrega o erro e
/// a interface o mostra).
class UploadOutcome {
  final bool ok;
  final String? error;

  const UploadOutcome.success()
      : ok = true,
        error = null;

  const UploadOutcome.failure(this.error) : ok = false;
}

/// Uma falha individual dentro de um lote de sincronização.
class SyncFailure {
  final MediaItem item;
  final String error;

  const SyncFailure({required this.item, required this.error});
}

class SyncResult {
  final int totalPending;
  final int successfulUploads;
  final int failedUploads;
  final List<SyncFailure> failures;

  const SyncResult({
    required this.totalPending,
    required this.successfulUploads,
    required this.failedUploads,
    this.failures = const [],
  });
}

class WebDavSyncService {
  final AppConfig config;
  final http.Client _client;
  final ApiClient _apiClient;

  /// Prazo de cada chamada do caminho de sync (#97): requisição
  /// travada vira falha nomeada, nunca fila parada pra sempre.
  static const Duration requestTimeout = Duration(seconds: 30);

  WebDavSyncService({
    required this.config,
    http.Client? client,
    ApiClient? apiClient,
  })  : _client = client ?? http.Client(),
        _apiClient = apiClient ?? ApiClient(config: config, client: client);

  Map<String, String> get _headers {
    final headers = <String, String>{};
    if (config.username.isNotEmpty && config.password.isNotEmpty) {
      final credentials = '${config.username}:${config.password}';
      headers['Authorization'] =
          'Basic ${base64.encode(utf8.encode(credentials))}';
    } else if (config.password.isNotEmpty) {
      headers['Authorization'] = 'Bearer ${config.password}';
    }
    return headers;
  }

  /// Garante a cadeia de coleções-pai de um caminho DAV
  /// (`/dav/Timeline`, `/dav/Timeline/2026`, ...). WebDAV não
  /// cria pais: sem MKCOL, o PUT responde 409 e nada pousa no
  /// servidor — causa-raiz 1 do #97, provada contra o servidor
  /// real. `405` (coleção já existe) também é sucesso.
  Future<String?> _ensureCollections(String storageDirPath) async {
    final segments =
        storageDirPath.split('/').where((s) => s.isNotEmpty).toList();
    var current = '';
    for (final segment in segments) {
      current = '$current/$segment';
      final uri = Uri.parse('${config.cleanBaseUrl}/dav$current');
      try {
        final request = http.Request('MKCOL', uri)..headers.addAll(_headers);
        final response = await _client.send(request).timeout(requestTimeout);
        await response.stream.drain<void>();
        if (response.statusCode == 405 ||
            (response.statusCode >= 200 && response.statusCode < 300)) {
          continue;
        }
        return 'ERR_DAV_MKCOL_${response.statusCode}';
      } on TimeoutException {
        return 'ERR_TIMEOUT';
      } catch (e) {
        return 'ERR_REDE: $e';
      }
    }
    return null;
  }

  UploadOutcome _fail(MediaItem item, String error) {
    item.syncStatus = SyncStatus.failed;
    item.lastError = error;
    return UploadOutcome.failure(error);
  }

  /// Sincroniza um item de mídia para o WebDAV do Mocambo com
  /// deduplicação prévia e metadados de origem. Devolve o desfecho
  /// com o motivo nomeado em caso de falha e o registra no item
  /// (`syncStatus = failed`, `lastError`).
  Future<UploadOutcome> uploadMediaDetailed(MediaItem item) async {
    final file = File(item.filePath);
    if (!file.existsSync()) {
      return _fail(item, 'ERR_ARQUIVO_SUMIU');
    }

    final year = item.createdAt.year.toString();
    final month = item.createdAt.month.toString().padLeft(2, '0');
    final storageDir = '/Timeline/$year/$month';
    final storagePath = '$storageDir/${item.fileName}';

    // 1. Pré-checagem de deduplicação por hash SHA-256 no servidor
    final alreadyExists = await _apiClient.checkHash(item.sha256);
    if (alreadyExists) {
      final linked = await _apiClient.dedupFile(
        hash: item.sha256,
        storagePath: storagePath,
        fileName: item.fileName,
        source: item.source,
        originalPath: item.originalRelativePath,
      );
      if (linked) {
        item.syncStatus = SyncStatus.synced;
        item.lastError = null;
        return const UploadOutcome.success();
      }
    }

    // 2. Coleções-pai antes do PUT (sem elas, 409 — #97)
    final collectionError = await _ensureCollections(storageDir);
    if (collectionError != null) {
      return _fail(item, collectionError);
    }

    // 3. Upload completo via WebDAV PUT com cabeçalhos de contexto
    try {
      final bytes = await file.readAsBytes();
      final targetUri = Uri.parse('${config.cleanBaseUrl}/dav$storagePath');

      final headers = Map<String, String>.from(_headers);
      headers['X-Mocambo-Source'] = item.source;
      if (item.originalRelativePath.isNotEmpty) {
        headers['X-Mocambo-Original-Path'] = item.originalRelativePath;
      }

      final response = await _client
          .put(
            targetUri,
            headers: headers,
            body: bytes,
          )
          .timeout(requestTimeout);

      if (response.statusCode >= 200 && response.statusCode < 300) {
        item.syncStatus = SyncStatus.synced;
        item.lastError = null;
        return const UploadOutcome.success();
      }
      return _fail(item, 'ERR_DAV_PUT_${response.statusCode}');
    } on TimeoutException {
      return _fail(item, 'ERR_TIMEOUT');
    } catch (e) {
      return _fail(item, 'ERR_REDE: $e');
    }
  }

  /// Atalho booleano de [uploadMediaDetailed] para os chamadores
  /// que só precisam saber se subiu (o motivo fica no item).
  Future<bool> uploadMedia(MediaItem item) async =>
      (await uploadMediaDetailed(item)).ok;

  /// Sincroniza em lote os itens pendentes e os que falharam na
  /// última tentativa (a fila é retomável: falha não é descarte).
  Future<SyncResult> syncPendingMedia(
    List<MediaItem> items, {
    void Function(int current, int total)? onProgress,
  }) async {
    final pending = items
        .where((item) =>
            item.syncStatus == SyncStatus.pending ||
            item.syncStatus == SyncStatus.failed)
        .toList();
    int success = 0;
    int failed = 0;
    final failures = <SyncFailure>[];

    for (int i = 0; i < pending.length; i++) {
      onProgress?.call(i + 1, pending.length);
      final outcome = await uploadMediaDetailed(pending[i]);
      if (outcome.ok) {
        success++;
      } else {
        failed++;
        failures.add(
          SyncFailure(
              item: pending[i], error: outcome.error ?? 'ERR_DESCONHECIDO'),
        );
      }
    }

    return SyncResult(
      totalPending: pending.length,
      successfulUploads: success,
      failedUploads: failed,
      failures: failures,
    );
  }

  void close() {
    _client.close();
  }
}
