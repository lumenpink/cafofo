//! Contrato do DocumentsProvider Android (#62): sem SDK Android no
//! ambiente, o que dá para travar em teste é o contrato no
//! repositório — declaração no manifesto, operações SAF no Kotlin,
//! rotas reais do servidor e a ponte Dart. Compilação do Kotlin é
//! da CI (build do APK); comportamento em aparelho é da Lumen.

use std::fs;
use std::path::Path;

fn read(path: &str) -> String {
    fs::read_to_string(Path::new(path))
        .unwrap_or_else(|e| panic!("{path} deve existir: {e}"))
}

#[test]
fn manifesto_declara_provedor_saf() {
    let manifest = read("mobile/android/app/src/main/AndroidManifest.xml");
    for expected in [
        ".MocamboDocumentsProvider",
        "in.twolp.mocambo.documents",
        "android.permission.MANAGE_DOCUMENTS",
        "android.content.action.DOCUMENTS_PROVIDER",
        "android:grantUriPermissions=\"true\"",
        "android:exported=\"true\"",
    ] {
        assert!(
            manifest.contains(expected),
            "AndroidManifest.xml deve conter {expected}"
        );
    }
}

#[test]
fn kotlin_implementa_operacoes_saf_sobre_rotas_reais() {
    let kotlin = read(
        "mobile/android/app/src/main/kotlin/in/twolp/mocambo/MocamboDocumentsProvider.kt",
    );
    for expected in [
        "DocumentsProvider",
        "queryRoots",
        "queryDocument",
        "queryChildDocuments",
        "openDocument",
        "createDocument",
        "deleteDocument",
        "renameDocument",
        "isChildDocument",
        "getDocumentType",
        // Rotas reais existentes, nada inventado:
        "/api/sync/manifest",
        "/dav/",
        "/api/sync/files/",
        "confirm=all",
        "/api/sync/tombstones/ack",
        "x-mocambo-base-sha256",
        "x-mocambo-declared-mtime",
        // Mesmo dispositivo do cliente Dart:
        "\"app\"",
        // Configuração que o app já persiste (provedor acorda sem Flutter):
        "config.json",
    ] {
        assert!(
            kotlin.contains(expected),
            "MocamboDocumentsProvider.kt deve conter {expected}"
        );
    }
}

#[test]
fn ponte_flutter_avisa_mudanca_pelo_canal() {
    let dart = read("mobile/lib/services/documents_provider.dart");
    assert!(dart.contains("in.twolp.mocambo/documents"));
    assert!(dart.contains("notifyChanged"));
    let main = read("mobile/lib/main.dart");
    assert!(
        main.contains("DocumentsProviderBridge"),
        "main.dart deve avisar o provedor ao carregar/salvar configuração"
    );
    let activity = read("mobile/android/app/src/main/kotlin/in/twolp/mocambo/MainActivity.kt");
    assert!(activity.contains("in.twolp.mocambo/documents"));
    assert!(activity.contains("notifyChanged"));
}
