import 'dart:convert';
import 'package:http/http.dart' as http;
import '../config/app_config.dart';
import '../models/search_result.dart';

class ApiClient {
  final AppConfig config;
  final http.Client _client;

  ApiClient({
    required this.config,
    http.Client? client,
  }) : _client = client ?? http.Client();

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

  /// Realiza o handshake com o backend checando o endpoint /health.
  Future<bool> handshake() async {
    if (!config.isConfigured) return false;
    try {
      final uri = Uri.parse(config.healthUrl);
      final response = await _client
          .get(uri, headers: _headers)
          .timeout(const Duration(seconds: 5));
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Checa se o arquivo existe e o hash confere no servidor via HEAD /api/files/check/{hash}
  Future<bool> checkFileExists(String sha256) async {
    try {
      final uri = Uri.parse('${config.cleanBaseUrl}/api/files/check/$sha256');
      // Timeout (#97): esta chamada está no caminho de sync; sem
      // prazo, uma requisição travada parava a fila pra sempre.
      final response = await _client
          .head(uri, headers: _headers)
          .timeout(const Duration(seconds: 30));
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Prazo de remoção automática deste dispositivo (ADR-007, #65):
  /// padrão 90 dias no servidor, configurável por dispositivo.
  Future<int?> getRetentionDays(String deviceId) async {
    try {
      final uri = Uri.parse(
          '${config.cleanBaseUrl}/api/sync/retention?device_id=$deviceId');
      final response = await _client.get(uri, headers: _headers);
      if (response.statusCode != 200) return null;
      final data = jsonDecode(response.body) as Map<String, dynamic>;
      return data['retention_days'] as int?;
    } catch (_) {
      return null;
    }
  }

  Future<bool> setRetentionDays(String deviceId, int retentionDays) async {
    try {
      final uri = Uri.parse('${config.cleanBaseUrl}/api/sync/retention');
      final headers = Map<String, String>.from(_headers);
      headers['Content-Type'] = 'application/json';
      final response = await _client.put(uri,
          headers: headers,
          body: jsonEncode(
              {'device_id': deviceId, 'retention_days': retentionDays}));
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Favoritos sincronizados (ADR-007, #66): estado da usuária no
  /// servidor, vale em todos os dispositivos e na web.
  Future<List<String>> getFavorites() async {
    try {
      final uri = Uri.parse('${config.cleanBaseUrl}/api/sync/favorites');
      final response = await _client.get(uri, headers: _headers);
      if (response.statusCode != 200) return [];
      final data = jsonDecode(response.body) as Map<String, dynamic>;
      return (data['favorites'] as List<dynamic>? ?? [])
          .map((e) => e as String)
          .toList();
    } catch (_) {
      return [];
    }
  }

  Future<bool> setFavorite(String path, bool favorite) async {
    try {
      if (favorite) {
        final uri = Uri.parse('${config.cleanBaseUrl}/api/sync/favorites');
        final headers = Map<String, String>.from(_headers);
        headers['Content-Type'] = 'application/json';
        final response = await _client.put(uri,
            headers: headers, body: jsonEncode({'path': path}));
        return response.statusCode == 200;
      }
      final uri = Uri.parse(
          '${config.cleanBaseUrl}/api/sync/favorites?path=${Uri.encodeComponent(path)}');
      final response = await _client.delete(uri, headers: _headers);
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Apagar em todos os dispositivos (ADR-007, #67): ação explícita
  /// com confirmação de escopo; diferente de remover só daqui (#65).
  Future<bool> deleteEverywhere(String path, {String deviceId = 'app'}) async {
    try {
      final encoded = path.split('/').map(Uri.encodeComponent).join('/');
      final uri = Uri.parse(
          '${config.cleanBaseUrl}/api/sync/files/$encoded?confirm=all&device_id=$deviceId');
      final response = await _client.delete(uri, headers: _headers);
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Tombstones pendentes para este dispositivo: apagar local e
  /// confirmar, para não ressuscitar arquivo apagado em todos.
  Future<List<String>> getPendingTombstones(String deviceId) async {
    try {
      final uri = Uri.parse(
          '${config.cleanBaseUrl}/api/sync/tombstones?device_id=$deviceId');
      final response = await _client.get(uri, headers: _headers);
      if (response.statusCode != 200) return [];
      final data = jsonDecode(response.body) as Map<String, dynamic>;
      return (data['tombstones'] as List<dynamic>? ?? [])
          .map((t) => (t as Map<String, dynamic>)['path'] as String)
          .toList();
    } catch (_) {
      return [];
    }
  }

  Future<bool> ackTombstones(String deviceId, List<String> paths) async {
    try {
      final uri = Uri.parse('${config.cleanBaseUrl}/api/sync/tombstones/ack');
      final headers = Map<String, String>.from(_headers);
      headers['Content-Type'] = 'application/json';
      final response = await _client.post(uri,
          headers: headers,
          body: jsonEncode({'device_id': deviceId, 'paths': paths}));
      return response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Alias semântico para verificação rápida de hash SHA-256.
  Future<bool> checkHash(String sha256) async => checkFileExists(sha256);

  /// Vincula um arquivo duplicado no servidor via POST /api/files/dedup evitando reenvio de bytes.
  Future<bool> dedupFile({
    required String hash,
    required String storagePath,
    required String fileName,
    String? source,
    String? originalPath,
  }) async {
    try {
      final uri = Uri.parse('${config.cleanBaseUrl}/api/files/dedup');
      final headers = Map<String, String>.from(_headers);
      headers['Content-Type'] = 'application/json';
      final payload = jsonEncode({
        'sha256': hash,
        'storage_path': storagePath,
        'file_name': fileName,
        'source': source,
        'original_path': originalPath,
      });
      final response = await _client
          .post(uri, headers: headers, body: payload)
          .timeout(const Duration(seconds: 30));
      return response.statusCode == 201 || response.statusCode == 200;
    } catch (_) {
      return false;
    }
  }

  /// Busca semântica e textual via GET /api/search?q=...
  Future<List<SearchResultItem>> search(String query,
      {int limit = 20, int offset = 0}) async {
    try {
      final uri = Uri.parse(
        '${config.cleanBaseUrl}/api/search?q=${Uri.encodeComponent(query)}&limit=$limit&offset=$offset',
      );
      final response = await _client.get(uri, headers: _headers);
      if (response.statusCode == 200) {
        final data = jsonDecode(response.body) as Map<String, dynamic>;
        final results = data['results'] as List<dynamic>? ?? [];
        return results
            .map((item) =>
                SearchResultItem.fromJson(item as Map<String, dynamic>))
            .toList();
      }
      return [];
    } catch (_) {
      return [];
    }
  }

  void close() {
    _client.close();
  }
}
