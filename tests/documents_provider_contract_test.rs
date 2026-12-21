//! Contrato do DocumentsProvider Android (#62): sem SDK Android no
//! ambiente, o que dá para travar em teste é o contrato no
//! repositório — declaração no manifesto, operações SAF no Kotlin,
//! rotas reais do servidor e a ponte Dart. Compilação do Kotlin é
//! da CI (build do APK); comportamento em aparelho é da Lumen.

use std::fs;
use std::path::Path;

fn read(path: &str) -> String {
    fs::read_to_string(Path::new(path)).unwrap_or_else(|e| panic!("{path} deve existir: {e}"))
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
    let kotlin =
        read("mobile/android/app/src/main/kotlin/in/twolp/mocambo/MocamboDocumentsProvider.kt");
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

/// Corpo de um método do provedor: da assinatura até o próximo
/// método (override ou private) da classe.
fn method_body(source: &str, method: &str) -> String {
    let start = source
        .find(&format!("fun {method}("))
        .unwrap_or_else(|| panic!("método {method} deve existir no provedor"));
    let rest = &source[start..];
    let mut end = rest.len();
    for marker in ["\n    override fun ", "\n    private fun "] {
        if let Some(pos) = rest[1..].find(marker) {
            end = end.min(pos + 1);
        }
    }
    rest[..end].to_string()
}

#[test]
fn consultas_respondem_do_snapshot_e_refresh_e_assincrono() {
    // #98: a consulta do seletor nunca espera rede. O refresh
    // síncrono bloqueante no caminho da consulta era o defeito;
    // o contrato (docs/dev/documents-provider.md) pede disparo
    // assíncrono e falha nomeada no resumo da raiz. A proibição
    // é por operação: nenhuma chama refresh direto — quem roda o
    // refresh é o requestRefresh, na thread do executor.
    let kotlin =
        read("mobile/android/app/src/main/kotlin/in/twolp/mocambo/MocamboDocumentsProvider.kt");
    for method in [
        "queryRoots",
        "queryDocument",
        "queryChildDocuments",
        "openDocument",
        "createDocument",
        "deleteDocument",
        "renameDocument",
    ] {
        let body = method_body(&kotlin, method);
        assert!(
            !body.contains("refresh("),
            "{method} não pode chamar refresh direto: consulta responde \
             do snapshot e só dispara o refresh assíncrono (#98)"
        );
        assert!(
            body.contains("requestRefresh()"),
            "{method} deve disparar o refresh assíncrono via requestRefresh (#98)"
        );
    }
    for expected in [
        // Disparo assíncrono do refresh, fora do caminho da consulta:
        "requestRefresh",
        // A falha de refresh vira estado nomeado e visível:
        "lastRefreshError",
        "Sem conexão com o servidor",
    ] {
        assert!(
            kotlin.contains(expected),
            "MocamboDocumentsProvider.kt deve conter {expected} (#98)"
        );
    }
}

#[test]
fn harness_de_prova_do_provider_versionado_no_repo() {
    // #98: a prova de verdade do provedor é o harness Robolectric
    // versionado, compilando o fonte real do app (nada de cópia),
    // rodando por um comando só (tools/provider-harness/run.sh).
    for path in [
        "tools/provider-harness/settings.gradle",
        "tools/provider-harness/build.gradle",
        "tools/provider-harness/gradlew",
        "tools/provider-harness/gradle/wrapper/gradle-wrapper.properties",
        "tools/provider-harness/gradle/wrapper/gradle-wrapper.jar",
        "tools/provider-harness/run.sh",
        "tools/provider-harness/src/main/java/in/twolp/mocambo/R.java",
        "tools/provider-harness/src/test/kotlin/in/twolp/mocambo/ProviderHarnessTest.kt",
    ] {
        assert!(
            Path::new(path).exists(),
            "{path} deve existir (harness versionado, #98)"
        );
    }
    let build = read("tools/provider-harness/build.gradle");
    assert!(
        build.contains("MocamboDocumentsProvider.kt"),
        "o harness compila o MocamboDocumentsProvider.kt real do app"
    );
    assert!(
        build.contains("robolectric"),
        "o harness exercita o provedor via Robolectric"
    );
    assert!(
        !build.contains("/home/"),
        "o harness não pode carregar caminho absoluto de uma máquina"
    );
    assert!(
        !Path::new(
            "tools/provider-harness/src/main/kotlin/in/twolp/mocambo/MocamboDocumentsProvider.kt"
        )
        .exists(),
        "o harness não pode carregar cópia do provedor: a fonte única é a do app"
    );
    let run = read("tools/provider-harness/run.sh");
    assert!(
        run.contains("gradlew"),
        "run.sh roda o harness pelo Gradle wrapper"
    );
    assert!(
        run.contains("mocambo.mode"),
        "run.sh exercita os cenários (modos) do harness"
    );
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
