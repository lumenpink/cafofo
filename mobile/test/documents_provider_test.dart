import 'package:flutter_test/flutter_test.dart';
import 'package:cafofo_mobile/config/app_config.dart';
import 'package:cafofo_mobile/services/documents_provider.dart';

void main() {
  test('payload da ponte: URL sem barra final e modo de autenticação', () {
    const basic = AppConfig(
      serverUrl: 'https://cafofo.exemplo/',
      username: 'lumen',
      password: 'segredo',
    );
    final payload = DocumentsProviderBridge.payloadFor(basic);
    expect(payload['serverUrl'], 'https://cafofo.exemplo');
    expect(payload['authMode'], 'basic');
    expect(payload['configured'], isTrue);
    // Senha não atravessa o canal: o provedor lê o config.json.
    expect(payload.containsKey('password'), isFalse);

    const bearer = AppConfig(
      serverUrl: 'https://cafofo.exemplo',
      password: 'token-de-servico',
    );
    expect(DocumentsProviderBridge.payloadFor(bearer)['authMode'], 'bearer');

    const empty = AppConfig();
    final emptyPayload = DocumentsProviderBridge.payloadFor(empty);
    expect(emptyPayload['configured'], isFalse);
    expect(emptyPayload['authMode'], 'none');
  });
}
