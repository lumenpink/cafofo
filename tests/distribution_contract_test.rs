use std::path::Path;
use std::process::Command;

#[test]
fn test_banca_catalog_manifest_schema() {
    let manifest_path = Path::new("deploy/banca-project.json");
    assert!(
        manifest_path.exists(),
        "deploy/banca-project.json deve existir com o schema da Banca"
    );

    let content = std::fs::read_to_string(manifest_path).expect("Falha ao ler manifest da Banca");
    let json: serde_json::Value =
        serde_json::from_str(&content).expect("JSON inválido em banca-project.json");

    assert_eq!(json["name"], "cafofo");
    assert_eq!(json["forge"], "git.2lp.in");
    assert_eq!(json["slug"], "lumen/cafofo");
    assert_eq!(json["category"], "apps");
    assert!(json["topics"].is_array());
    let topics = json["topics"].as_array().unwrap();
    assert!(topics.iter().any(|t| t == "webdav"));
    assert!(topics.iter().any(|t| t == "storage"));
    assert!(topics.iter().any(|t| t == "flutter"));
}

#[test]
fn test_fastlane_metadata_structure() {
    let base_fastlane = Path::new("mobile/fastlane/metadata/android/in.twolp.cafofo");
    assert!(
        base_fastlane.exists(),
        "Estrutura Fastlane in.twolp.cafofo deve existir"
    );

    for locale in &["pt-BR", "en-US"] {
        let loc_dir = base_fastlane.join(locale);
        assert!(loc_dir.exists(), "Diretório locale {} deve existir", locale);
        assert!(
            loc_dir.join("title.txt").exists(),
            "title.txt ausente para {}",
            locale
        );
        assert!(
            loc_dir.join("short_description.txt").exists(),
            "short_description.txt ausente para {}",
            locale
        );
        assert!(
            loc_dir.join("full_description.txt").exists(),
            "full_description.txt ausente para {}",
            locale
        );

        let icon_path = loc_dir.join("icon.png");
        assert!(icon_path.exists(), "icon.png ausente para {}", locale);

        // Mutação: validar magic bytes de PNG (\x89PNG\r\n\x1a\n)
        let icon_bytes = std::fs::read(&icon_path).expect("Falha ao ler icon.png");
        assert!(icon_bytes.len() >= 8, "Ícone Fastlane muito pequeno");
        assert_eq!(
            &icon_bytes[0..8],
            &[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A],
            "Ícone deve ser um PNG válido com assinatura padrão"
        );
    }
}

#[test]
fn test_packaging_script_and_workflow() {
    let script_path = Path::new("scripts/package-apk.sh");
    assert!(script_path.exists(), "scripts/package-apk.sh deve existir");

    let workflow_path = Path::new(".github/workflows/ci.yml");
    assert!(
        workflow_path.exists(),
        ".github/workflows/ci.yml deve existir para governança CI/CD"
    );

    let workflow_content = std::fs::read_to_string(workflow_path).expect("Falha ao ler workflow");
    assert!(
        workflow_content.contains("package-apk.sh") || workflow_content.contains("pratilera"),
        "Workflow de CI deve orquestrar empacotamento ou sync com a Pratilera"
    );

    // Mutação: script com flag desconhecida deve falhar graciosamente com exit code 1
    let output = Command::new("bash")
        .arg("scripts/package-apk.sh")
        .arg("--opcao-inexistente")
        .output()
        .expect("Falha ao executar script com flag inválida");
    assert!(
        !output.status.success(),
        "Script com flag desconhecida deve falhar"
    );
}

#[test]
fn test_apk_flutter_and_r2_contract() {
    let script_path = Path::new("scripts/package-apk.sh");
    assert!(script_path.exists());
    let script_content = std::fs::read_to_string(script_path).expect("Falha ao ler package-apk.sh");

    assert!(
        script_content.contains("gost-ci-flutter"),
        "package-apk.sh deve utilizar sub-imagem gost-ci-flutter para build hermético"
    );
    assert!(
        script_content.contains("twolp-bucket"),
        "package-apk.sh deve suportar upload para twolp-bucket (bucket.2lp.in)"
    );
    assert!(
        script_content.contains("IS_REAL_BUILD"),
        "package-apk.sh deve controlar o status do build real via IS_REAL_BUILD"
    );
    assert!(
        script_content.contains("Pulando upload para o bucket R2"),
        "package-apk.sh deve blindar upload para R2 contra stubs de contingencia"
    );
    assert!(
        script_content.contains("--volumes-from"),
        "package-apk.sh deve suportar --volumes-from para runners em ambiente DooD (Docker-out-of-Docker)"
    );
    assert!(
        script_content.contains("CURRENT_CONTAINER"),
        "package-apk.sh deve inspecionar CURRENT_CONTAINER para propagação de volumes"
    );
    assert!(
        script_content.contains("/proc/self/mountinfo"),
        "package-apk.sh deve consultar /proc/self/mountinfo para resolver container DooD sob rede host"
    );
    assert!(
        script_content.contains("/containers/"),
        "package-apk.sh deve extrair ID canônico de container a partir de /containers/<CID>"
    );
    // #30: assinatura hermética em DooD não pode adicionar binds de
    // host (o daemon não enxerga caminhos do container do runner).
    assert!(
        script_content.contains("DOOD_VOLUMES_FROM"),
        "package-apk.sh deve registrar DOOD_VOLUMES_FROM ao usar --volumes-from (#30)"
    );
    assert!(
        !script_content.contains("-v \"$SCRIPT_DIR:/scripts\""),
        "assinatura não deve bind-montar $SCRIPT_DIR em /scripts (#30)"
    );
    assert!(
        script_content.contains("CAFOFO_KEYSTORE_PROPS"),
        "assinatura em DooD deve passar caminhos da keystore por ambiente (#30)"
    );
    assert!(
        script_content.contains("--android-skip-build-dependency-validation"),
        "package-apk.sh deve passar --android-skip-build-dependency-validation ao flutter build apk"
    );
}

#[test]
fn test_gradle_wrapper_compatibility() {
    let wrapper_props_path = Path::new("mobile/android/gradle/wrapper/gradle-wrapper.properties");
    assert!(wrapper_props_path.exists());
    let content = std::fs::read_to_string(wrapper_props_path)
        .expect("Falha ao ler gradle-wrapper.properties");
    assert!(
        content.contains("gradle-9.3.1"),
        "gradle-wrapper.properties deve apontar para Gradle 9.3.1 compatível com Flutter 3.50.0"
    );
}

#[test]
fn test_android_release_signing_config() {
    let build_gradle_path = Path::new("mobile/android/app/build.gradle.kts");
    assert!(build_gradle_path.exists());
    let content =
        std::fs::read_to_string(build_gradle_path).expect("Falha ao ler build.gradle.kts");
    assert!(
        content.contains("in_twolp_release.keystore"),
        "build.gradle.kts deve referenciar in_twolp_release.keystore no signingConfigs"
    );
    assert!(
        content.contains("signingConfigs.getByName(\"release\")")
            || content.contains("signingConfig = signingConfigs[\"release\"]"),
        "build.gradle.kts deve associar signingConfig de release no buildTypes.release"
    );
}

#[test]
fn test_package_apk_validates_sovereign_signature() {
    let script_path = Path::new("scripts/package-apk.sh");
    assert!(script_path.exists());
    let script_content = std::fs::read_to_string(script_path).expect("Falha ao ler package-apk.sh");
    assert!(
        script_content.contains("CN=in.twolp"),
        "package-apk.sh deve validar a assinatura soberana CN=in.twolp antes de prosseguir"
    );
}

#[test]
fn test_banca_dispatch_contract() {
    // O script notify-banca.sh permanece como ferramenta da Banca e
    // mantém a chamada de dispatch autenticada (contrato do #85 no
    // nível do script). A fiação da CI mudou no ticket #139 (decisão
    // da dona de 2026-12-25, molde do Lauda): a CI publica o pacote
    // e notifica o Gossnab (ci_ready OIDC), e quem despacha a
    // entrega pra Banca/Pratilera é o Gossnab, pro Kombinat — o
    // dispatch direto pra Banca segue fora do workflow.
    let script_path = Path::new("scripts/package-apk.sh");
    assert!(script_path.exists());
    let script_content = std::fs::read_to_string(script_path).expect("Falha ao ler package-apk.sh");

    assert!(
        script_content.contains(
            "https://git.2lp.in/api/v1/repos/lumen/banca/actions/workflows/ci.yml/dispatches"
        ),
        "package-apk.sh deve conter chamada de dispatch para a Banca"
    );
    assert!(
        script_content.contains("GIT_2LP_TOKEN"),
        "package-apk.sh deve consumir GIT_2LP_TOKEN para autenticar o dispatch"
    );

    let workflow_path = Path::new(".github/workflows/ci.yml");
    assert!(workflow_path.exists());
    let workflow_content = std::fs::read_to_string(workflow_path).expect("Falha ao ler ci.yml");
    assert!(
        !workflow_content.contains("GIT_2LP_TOKEN"),
        ".github/workflows/ci.yml não usa o token legado GIT_2LP_TOKEN: a publicação usa o token da forja dos secrets do repo (molde do Lauda, #139)"
    );
    assert!(
        !workflow_content.contains("notify-banca"),
        ".github/workflows/ci.yml não despacha direto pra Banca: quem despacha a entrega é o Gossnab, pro Kombinat (#139)"
    );
    assert!(
        workflow_content.contains("webhooks/github"),
        ".github/workflows/ci.yml notifica o Gossnab pelo receptor ci_ready (molde do Lauda, #139)"
    );
}

#[test]
fn test_ci_deploy_apk_job_contract() {
    let workflow_path = Path::new(".github/workflows/ci.yml");
    assert!(workflow_path.exists());
    let workflow = std::fs::read_to_string(workflow_path).expect("Falha ao ler ci.yml");

    // Requisito 1: Job dedicado build-apk executando no runner host para preservar Node.js
    assert!(
        workflow.contains("build-apk:"),
        ".github/workflows/ci.yml deve declarar o job dedicado 'build-apk'"
    );
    let deploy_apk_block = workflow
        .split("build-apk:")
        .nth(1)
        .expect("build-apk ausente")
        .split("build-container:")
        .next()
        .expect("build-container ausente");
    assert!(
        !deploy_apk_block.contains("container:"),
        "O job build-apk não deve declarar container no job level para não quebrar Node.js no runner act"
    );
    assert!(
        deploy_apk_block.contains("docker pull ghcr.io/lumenpink/gost-ci-flutter:latest"),
        "build-apk deve realizar pull explícito da imagem gost-ci-flutter para execução via Docker host"
    );

    // Requisito 2: o APK vira artefato do Actions nomeado pela versão
    // canônica (a entrega pra Pratilera é do Kombinat, sob despacho do
    // Gossnab — gossnab#111), com validação de integridade antes.
    assert!(
        deploy_apk_block.contains("actions/upload-artifact"),
        "build-apk deve subir o APK como artefato do Actions"
    );
    assert!(
        deploy_apk_block.contains("cafofo-apk-${{ steps.meta.outputs.version }}"),
        "build-apk deve nomear o artefato do APK pela versão canônica"
    );
    assert!(
        deploy_apk_block.contains("site/cafofo.apk"),
        "build-apk deve preservar o caminho canônico site/cafofo.apk do APK gerado"
    );
    assert!(
        !deploy_apk_block.contains("cccp package upload"),
        "build-apk não publica pros pacotes da forja: quem publica é o job publish, a jusante dos builds (molde do Lauda, #139)"
    );
    assert!(
        deploy_apk_block.contains("10485760"),
        "build-apk deve validar o tamanho mínimo de 10MB do APK antes do upload"
    );

    // Requisito 3: Ausência de deploy direto legado (R2 / trigger-pratilera)
    assert!(
        !workflow.contains("twolp-bucket/cafofo.apk"),
        "ci.yml não deve fazer upload direto para R2 (CD centralizada no Kombinat)"
    );
    assert!(
        !workflow.contains("trigger-pratilera:"),
        "ci.yml não deve conter job legado trigger-pratilera"
    );
}

#[test]
fn test_flutter_canonical_version_injection() {
    let script_path = Path::new("scripts/package-apk.sh");
    assert!(script_path.exists());
    let script = std::fs::read_to_string(script_path).expect("Falha ao ler package-apk.sh");

    // Requisito: Injeção de --build-name e --build-number e sincronização pubspec
    assert!(
        script.contains("--build-name="),
        "package-apk.sh deve injetar --build-name no flutter build apk"
    );
    assert!(
        script.contains("--build-number="),
        "package-apk.sh deve injetar --build-number no flutter build apk"
    );
    assert!(
        script.contains("pubspec.yaml"),
        "package-apk.sh deve sincronizar a versão canônica no mobile/pubspec.yaml"
    );
    // Mutação: garantir proteção estrita de tamanho mínimo (10MB = 10485760 bytes)
    assert!(
        script.contains("10485760"),
        "package-apk.sh deve validar limite estrito de 10MB para classificar IS_REAL_BUILD"
    );
}
