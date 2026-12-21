use axum::http::StatusCode;
use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use tempfile::tempdir;
use tokio::net::TcpListener;

#[test]
fn test_mobile_flutter_project_structure() {
    let pubspec_path = Path::new("mobile/pubspec.yaml");
    assert!(
        pubspec_path.exists(),
        "mobile/pubspec.yaml deve existir no repositório"
    );

    let pubspec_content = fs::read_to_string(pubspec_path).unwrap();
    assert!(
        pubspec_content.contains("name: mocambo_mobile"),
        "pubspec.yaml deve declarar mocambo_mobile"
    );

    let offload_mgr_path = Path::new("mobile/lib/services/offload_manager.dart");
    assert!(
        offload_mgr_path.exists(),
        "mobile/lib/services/offload_manager.dart deve existir"
    );

    let offload_content = fs::read_to_string(offload_mgr_path).unwrap();
    assert!(
        offload_content.contains("90"),
        "OffloadManager deve implementar a remoção automática de 90 dias (ADR-007)"
    );
    assert!(
        offload_content.contains("/api/files/check/"),
        "OffloadManager deve validar o hash via /api/files/check/"
    );

    assert!(
        Path::new("mobile/lib/views/gallery_page.dart").exists(),
        "GalleryPage deve existir"
    );
    assert!(
        Path::new("mobile/lib/views/search_page.dart").exists(),
        "SearchPage deve existir"
    );
}

#[tokio::test]
async fn test_mobile_contract_api_endpoints() {
    let temp = tempdir().unwrap();
    let config = Config::new_for_test(temp.path());
    let db = Database::init(&config.db_path).unwrap();

    let app = create_app(config.clone(), db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{}", addr);

    let photo_bytes = b"Foto simulada tirada pela camera do smartphone";
    let mut hasher = Sha256::new();
    hasher.update(photo_bytes);
    let photo_hash = hex::encode(hasher.finalize());

    // 1. Simulação Mobile: Antes de sincronizar, a checagem de hash deve retornar 404 (não pode apagar localmente)
    let head_before = client
        .head(format!("{}/api/files/check/{}", base_url, photo_hash))
        .send()
        .await
        .unwrap();
    assert_eq!(head_before.status(), StatusCode::NOT_FOUND);

    // 2. Simulação Mobile: Upload via WebDAV PUT da foto
    let put_res = client
        .put(format!("{}/dav/Timeline/camera_photo.jpg", base_url))
        .body(photo_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert!(put_res.status().is_success());

    // 3. Simulação Mobile: Após sincronizar, a checagem de hash deve retornar 200 OK (autoriza offload)
    let head_after = client
        .head(format!("{}/api/files/check/{}", base_url, photo_hash))
        .send()
        .await
        .unwrap();
    assert_eq!(head_after.status(), StatusCode::OK);

    // 4. Simulação Mobile: Consulta GET /api/files/check/{hash} retorna os metadados esperados pelo app
    let get_meta = client
        .get(format!("{}/api/files/check/{}", base_url, photo_hash))
        .send()
        .await
        .unwrap();
    assert_eq!(get_meta.status(), StatusCode::OK);
    let meta_json: serde_json::Value = get_meta.json().await.unwrap();
    assert_eq!(meta_json["exists"], true);
    assert_eq!(meta_json["sha256"], photo_hash);
    assert_eq!(meta_json["file_name"], "camera_photo.jpg");
}

#[test]
fn test_mobile_visual_identity_canonical_mocambo() {
    // Android Manifest
    let android_manifest =
        fs::read_to_string("mobile/android/app/src/main/AndroidManifest.xml").unwrap();
    assert!(
        android_manifest.contains("android:label=\"Mocambo\""),
        "AndroidManifest.xml deve declarar android:label=\"Mocambo\""
    );

    // Flutter main.dart
    let main_dart = fs::read_to_string("mobile/lib/main.dart").unwrap();
    assert!(
        main_dart.contains("title: 'Mocambo'"),
        "mobile/lib/main.dart deve declarar title: 'Mocambo'"
    );

    // Linux GTK
    let linux_app = fs::read_to_string("mobile/linux/runner/my_application.cc").unwrap();
    assert!(
        linux_app.contains("gtk_header_bar_set_title(header_bar, \"Mocambo\");"),
        "my_application.cc deve definir header bar como Mocambo"
    );
    assert!(
        linux_app.contains("gtk_window_set_title(window, \"Mocambo\");"),
        "my_application.cc deve definir window title como Mocambo"
    );

    // Windows
    let win_rc = fs::read_to_string("mobile/windows/runner/Runner.rc").unwrap();
    assert!(win_rc.contains("\"ProductName\", \"Mocambo\""));
    let win_main = fs::read_to_string("mobile/windows/runner/main.cpp").unwrap();
    assert!(win_main.contains("window.Create(L\"Mocambo\", origin, size)"));

    // macOS
    let macos_info = fs::read_to_string("mobile/macos/Runner/Configs/AppInfo.xcconfig").unwrap();
    assert!(macos_info.contains("PRODUCT_NAME = Mocambo"));

    // iOS
    let ios_info = fs::read_to_string("mobile/ios/Runner/Info.plist").unwrap();
    assert!(ios_info.contains("<string>Mocambo</string>"));

    // Web
    let web_manifest = fs::read_to_string("mobile/web/manifest.json").unwrap();
    assert!(web_manifest.contains("\"name\": \"Mocambo\""));
}

#[test]
fn test_settings_page_editable_form_and_no_defaults() {
    let app_config_content = fs::read_to_string("mobile/lib/config/app_config.dart").unwrap();
    assert!(
        !app_config_content.contains("'http://127.0.0.1:8080'"),
        "AppConfig não deve conter URL de servidor default pré-configurada"
    );
    assert!(
        !app_config_content.contains("'default'"),
        "AppConfig não deve conter usuário default pré-configurado"
    );
    assert!(
        app_config_content.contains("isConfigured"),
        "AppConfig deve expor getter isConfigured"
    );

    let settings_content = fs::read_to_string("mobile/lib/views/settings_page.dart").unwrap();
    assert!(
        settings_content.contains("TextFormField") || settings_content.contains("TextField"),
        "SettingsPage deve possuir campos de entrada de texto"
    );
    assert!(
        settings_content.contains("Testar Conexão"),
        "SettingsPage deve possuir ação de testar conexão"
    );
    assert!(
        settings_content.contains("Salvar"),
        "SettingsPage deve possuir ação de salvar"
    );
}

#[test]
fn test_mobile_permissions_and_media_scanner_contract() {
    let android_manifest =
        fs::read_to_string("mobile/android/app/src/main/AndroidManifest.xml").unwrap();
    assert!(
        android_manifest.contains("android.permission.INTERNET"),
        "AndroidManifest.xml deve declarar a permissão INTERNET"
    );
    assert!(
        android_manifest.contains("android.permission.READ_MEDIA_IMAGES"),
        "AndroidManifest.xml deve declarar a permissão READ_MEDIA_IMAGES"
    );

    let ios_plist = fs::read_to_string("mobile/ios/Runner/Info.plist").unwrap();
    assert!(
        ios_plist.contains("NSPhotoLibraryUsageDescription"),
        "Info.plist deve declarar permissão para leitura de fotos"
    );

    let scanner_path = Path::new("mobile/lib/services/media_scanner.dart");
    assert!(
        scanner_path.exists(),
        "mobile/lib/services/media_scanner.dart deve existir"
    );

    let scanner_content = fs::read_to_string(scanner_path).unwrap();
    assert!(
        scanner_content.contains("MediaScanner"),
        "media_scanner.dart deve declarar a classe MediaScanner"
    );
    assert!(
        scanner_content.contains("scanDirectory"),
        "media_scanner.dart deve declarar o método scanDirectory"
    );
}

#[test]
fn test_mobile_handshake_and_sync_contract() {
    let api_client_code = fs::read_to_string("mobile/lib/services/api_client.dart").unwrap();
    assert!(
        api_client_code.contains("handshake"),
        "api_client.dart deve conter o método handshake()"
    );

    let webdav_code = fs::read_to_string("mobile/lib/services/webdav_sync.dart").unwrap();
    assert!(
        webdav_code.contains("syncPendingMedia"),
        "webdav_sync.dart deve conter o método syncPendingMedia()"
    );

    let main_code = fs::read_to_string("mobile/lib/main.dart").unwrap();
    assert!(
        main_code.contains("handshake"),
        "main.dart deve utilizar o handshake antes de sincronizar"
    );
}

#[test]
fn test_mobile_source_classification_and_dedup_contract() {
    let scanner_code = fs::read_to_string("mobile/lib/services/media_scanner.dart").unwrap();
    assert!(
        scanner_code.contains("detectSource"),
        "media_scanner.dart deve conter método detectSource"
    );
    assert!(
        scanner_code.contains("source"),
        "MediaItem deve conter o campo source"
    );
    assert!(
        scanner_code.contains("originalRelativePath"),
        "MediaItem deve conter o campo originalRelativePath"
    );

    let api_client_code = fs::read_to_string("mobile/lib/services/api_client.dart").unwrap();
    assert!(
        api_client_code.contains("dedupFile"),
        "api_client.dart deve conter método dedupFile"
    );

    let sync_code = fs::read_to_string("mobile/lib/services/webdav_sync.dart").unwrap();
    assert!(
        sync_code.contains("X-Mocambo-Source"),
        "webdav_sync.dart deve enviar header X-Mocambo-Source"
    );
    assert!(
        sync_code.contains("dedupFile"),
        "webdav_sync.dart deve chamar dedupFile para evitar upload duplicado"
    );

    let gallery_code = fs::read_to_string("mobile/lib/views/gallery_page.dart").unwrap();
    assert!(
        gallery_code.contains("WhatsApp"),
        "gallery_page.dart deve conter filtro para WhatsApp"
    );
    assert!(
        gallery_code.contains("Câmera") || gallery_code.contains("Camera"),
        "gallery_page.dart deve conter filtro para Câmera"
    );
}

#[test]
fn test_android_namespace_and_kotlin_package_contract() {
    let gradle_path = Path::new("mobile/android/app/build.gradle.kts");
    assert!(gradle_path.exists(), "build.gradle.kts deve existir");

    let gradle_content = fs::read_to_string(gradle_path).unwrap();
    assert!(
        gradle_content.contains("namespace = \"in.twolp.mocambo\""),
        "build.gradle.kts deve declarar namespace = \"in.twolp.mocambo\""
    );
    assert!(
        gradle_content.contains("applicationId = \"in.twolp.mocambo\""),
        "build.gradle.kts deve manter applicationId = \"in.twolp.mocambo\""
    );

    let old_kt = Path::new("mobile/android/app/src/main/kotlin/twolp/in/mocambo/MainActivity.kt");
    assert!(
        !old_kt.exists(),
        "Caminho invertido twolp/in/mocambo/MainActivity.kt nao deve mais existir"
    );

    let new_kt = Path::new("mobile/android/app/src/main/kotlin/in/twolp/mocambo/MainActivity.kt");
    assert!(
        new_kt.exists(),
        "Novo caminho canônico in/twolp/mocambo/MainActivity.kt deve existir"
    );

    let kt_content = fs::read_to_string(new_kt).unwrap();
    assert!(
        kt_content.contains("package `in`.twolp.mocambo"),
        "MainActivity.kt deve declarar package `in`.twolp.mocambo com crases de escape"
    );
}

#[test]
fn test_mobile_config_persistence_and_basic_auth_contract() {
    let app_config_path = Path::new("mobile/lib/config/app_config.dart");
    assert!(app_config_path.exists());
    let app_config = fs::read_to_string(app_config_path).unwrap();
    assert!(
        app_config.contains("defaultConfigFile"),
        "app_config.dart deve conter helper defaultConfigFile()"
    );

    let main_path = Path::new("mobile/lib/main.dart");
    let main_code = fs::read_to_string(main_path).unwrap();
    assert!(
        main_code.contains("ConfigStore"),
        "main.dart deve instanciar ConfigStore"
    );
    assert!(
        main_code.contains(".load()"),
        "main.dart deve carregar configuracoes persistentes com .load()"
    );
    assert!(
        main_code.contains(".save("),
        "main.dart deve salvar configuracoes duraveis com .save()"
    );

    let api_client_code = fs::read_to_string("mobile/lib/services/api_client.dart").unwrap();
    assert!(
        api_client_code.contains("Basic "),
        "api_client.dart deve enviar Authorization: Basic"
    );

    let webdav_code = fs::read_to_string("mobile/lib/services/webdav_sync.dart").unwrap();
    assert!(
        webdav_code.contains("Basic "),
        "webdav_sync.dart deve enviar Authorization: Basic"
    );

    let settings_code = fs::read_to_string("mobile/lib/views/settings_page.dart").unwrap();
    assert!(
        settings_code.contains("mocambo.lohn.in"),
        "settings_page.dart deve sugerir https://mocambo.lohn.in"
    );
}

#[test]
fn test_mobile_runtime_permissions_and_gallery_scan_contract() {
    let main_activity_path =
        Path::new("mobile/android/app/src/main/kotlin/in/twolp/mocambo/MainActivity.kt");
    assert!(main_activity_path.exists());
    let main_activity_code = fs::read_to_string(main_activity_path).unwrap();
    assert!(
        main_activity_code.contains("in.twolp.mocambo/permissions"),
        "MainActivity.kt deve registrar o MethodChannel in.twolp.mocambo/permissions"
    );
    assert!(
        main_activity_code.contains("requestStoragePermissions"),
        "MainActivity.kt deve tratar o metodo requestStoragePermissions"
    );

    let permission_service_path = Path::new("mobile/lib/services/permission_service.dart");
    assert!(
        permission_service_path.exists(),
        "permission_service.dart deve existir em mobile/lib/services/"
    );
    let perm_code = fs::read_to_string(permission_service_path).unwrap();
    assert!(
        perm_code.contains("requestStoragePermissions"),
        "permission_service.dart deve conter requestStoragePermissions()"
    );

    let main_path = Path::new("mobile/lib/main.dart");
    let main_code = fs::read_to_string(main_path).unwrap();
    assert!(
        main_code.contains("/storage/emulated/0/DCIM"),
        "main.dart deve listar caminho canonico /storage/emulated/0/DCIM"
    );
    assert!(
        main_code.contains("requestStoragePermissions"),
        "main.dart deve solicitar permissoes antes de escanear a galeria"
    );
}

#[test]
fn test_mobile_onboarding_and_sync_status_contract() {
    let gallery_path = Path::new("mobile/lib/views/gallery_page.dart");
    assert!(gallery_path.exists());
    let gallery_code = fs::read_to_string(gallery_path).unwrap();
    assert!(
        gallery_code.contains("Configurar Servidor"),
        "gallery_page.dart deve conter acao/banner de onboarding 'Configurar Servidor'"
    );
    assert!(
        gallery_code.contains("onOpenSettings"),
        "gallery_page.dart deve aceitar callback onOpenSettings"
    );

    let main_path = Path::new("mobile/lib/main.dart");
    let main_code = fs::read_to_string(main_path).unwrap();
    assert!(
        main_code.contains("onOpenSettings"),
        "main.dart deve fornecer onOpenSettings para alternar para tela de ajustes"
    );
    assert!(
        main_code.contains("_isSyncing"),
        "main.dart deve rastrear estado de sincronizacao com _isSyncing"
    );
}

#[test]
fn test_android_release_signing_fallback_contract() {
    // Ticket #103: a keystore da fábrica nunca sai de casa. O build de
    // release usa a signingConfig `release` só quando ela está completa
    // (keystore presente — build em casa); sem ela (CI do GitHub), cai
    // pra signingConfig `debug` embutida do AGP, de assinatura
    // descartável — quem assina de release é o Kombinat na delivery
    // (kombinat#75).
    let gradle_path = Path::new("mobile/android/app/build.gradle.kts");
    assert!(gradle_path.exists(), "build.gradle.kts deve existir");

    let gradle_content = fs::read_to_string(gradle_path).unwrap();
    assert!(
        gradle_content.contains("in_twolp_release.keystore"),
        "a signingConfig da fábrica continua montada a partir de ~/.android (build em casa)"
    );
    assert!(
        gradle_content.contains("storeFile != null"),
        "o buildType release deve conferir se a signingConfig da fábrica está completa antes de usá-la"
    );
    assert!(
        gradle_content.contains("signingConfigs.getByName(\"debug\")"),
        "sem a keystore da fábrica, o release deve cair pra signingConfig debug embutida do AGP (assinatura descartável)"
    );
}

#[test]
fn test_mobile_sync_reliability_contract_97() {
    // Ticket #97: a fila de sincronização do app andava na tela e
    // nada pousava no servidor. Causas provadas contra o servidor
    // real (comentário de investigação do ticket): PUT sem coleções
    // pai = 409; falha engolida sem motivo; fila só em memória;
    // varredura/hash pesados no isolate principal; chamadas sem
    // timeout. Contrato permanente: docs/dev/sync-do-app.md.
    let webdav_code = fs::read_to_string("mobile/lib/services/webdav_sync.dart").unwrap();
    assert!(
        webdav_code.contains("MKCOL"),
        "webdav_sync.dart deve garantir as coleções-pai com MKCOL antes do PUT (#97)"
    );
    assert!(
        webdav_code.contains("ERR_DAV_PUT_"),
        "webdav_sync.dart deve nomear o erro do PUT (ERR_DAV_PUT_<status>) em vez de engolir a falha (#97)"
    );
    assert!(
        webdav_code.contains("ERR_DAV_MKCOL_"),
        "webdav_sync.dart deve nomear o erro do MKCOL (ERR_DAV_MKCOL_<status>) (#97)"
    );
    assert!(
        webdav_code.contains(".timeout("),
        "toda chamada HTTP do caminho de sync deve ter timeout (#97)"
    );

    // Fila persistente e retomável: store próprio, usado pelo main.
    assert!(
        Path::new("mobile/lib/services/sync_queue_store.dart").exists(),
        "mobile/lib/services/sync_queue_store.dart deve existir: a fila persiste em disco (#97)"
    );
    let main_code = fs::read_to_string("mobile/lib/main.dart").unwrap();
    assert!(
        main_code.contains("SyncQueueStore"),
        "main.dart deve carregar e salvar a fila via SyncQueueStore (#97)"
    );
    assert!(
        main_code.contains("Isolate"),
        "main.dart deve rodar a varredura fora do isolate principal (#97)"
    );

    // Scanner: hash por stream, sem carregar o arquivo inteiro.
    let scanner_code = fs::read_to_string("mobile/lib/services/media_scanner.dart").unwrap();
    assert!(
        !scanner_code.contains("readAsBytes"),
        "media_scanner.dart não pode ler o arquivo inteiro pra calcular o hash (#97)"
    );
    assert!(
        scanner_code.contains("openRead"),
        "media_scanner.dart deve hashear por stream (openRead) (#97)"
    );

    // Item carrega o status de falha e o motivo nomeado.
    let item_code = fs::read_to_string("mobile/lib/models/media_item.dart").unwrap();
    assert!(
        item_code.contains("failed"),
        "media_item.dart deve ter o status failed no SyncStatus (#97)"
    );
    assert!(
        item_code.contains("lastError"),
        "media_item.dart deve carregar lastError com o motivo da falha (#97)"
    );

    // A prova ponta-a-ponta existe e é executável.
    assert!(
        Path::new("scripts/e2e-sync-local.sh").exists(),
        "scripts/e2e-sync-local.sh deve existir: é o harness da prova do sync contra o servidor real (#97)"
    );
    assert!(
        Path::new("mobile/test/sync_e2e_test.dart").exists(),
        "mobile/test/sync_e2e_test.dart deve existir: teste de integração do sync contra o servidor real (#97)"
    );
}
