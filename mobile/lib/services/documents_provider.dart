import 'dart:io';

import 'package:flutter/services.dart';

import '../config/app_config.dart';

/// Ponte com o DocumentsProvider Android (#62): o provedor Kotlin
/// lê o `config.json` direto (o seletor de arquivos o acorda sem o
/// app), então o canal só avisa que a configuração mudou para o
/// app de arquivos reler as raízes. Senha não atravessa o canal.
class DocumentsProviderBridge {
  static const MethodChannel _channel =
      MethodChannel('in.twolp.mocambo/documents');

  /// Payload descritivo da configuração (sem segredo), para o
  /// lado nativo e para teste.
  static Map<String, dynamic> payloadFor(AppConfig config) {
    final authMode = config.username.isNotEmpty && config.password.isNotEmpty
        ? 'basic'
        : config.password.isNotEmpty
            ? 'bearer'
            : 'none';
    return {
      'serverUrl': config.cleanBaseUrl,
      'configured': config.cleanBaseUrl.isNotEmpty,
      'authMode': authMode,
    };
  }

  /// Avisa o Android para reler raízes/filhos do provedor.
  /// Fora do Android ou sem o canal, é no-op silencioso.
  static Future<void> notifyChanged(AppConfig config) async {
    if (!Platform.isAndroid) return;
    try {
      await _channel.invokeMethod<void>('notifyChanged', payloadFor(config));
    } on MissingPluginException {
      // Build sem a camada Android do provedor: nada a avisar.
    } on PlatformException {
      // Aviso é otimização; o provedor relê no próximo refresh.
    }
  }
}
