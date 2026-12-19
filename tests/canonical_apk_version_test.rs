//! Contrato da versão canônica do APK e dos pacotes (gost#87, #93).
//! Spec permanente: docs/dev/versao-canonica-apk.md

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};

fn repo_version() -> String {
    std::fs::read_to_string("VERSION")
        .expect("VERSION deve existir na raiz")
        .trim()
        .to_string()
}

fn dev_counter(version: &str) -> String {
    // Espelha a derivação de scripts/package-apk.sh: dev.NN da versão.
    let marker = "dev.";
    let start = version
        .find(marker)
        .expect("versão de desenvolvimento deve ter contador dev.NN")
        + marker.len();
    let digits: String = version[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    assert!(!digits.is_empty(), "contador dev vazio em {version}");
    digits
}

#[test]
fn workflow_nao_deriva_versao_com_sufixo() {
    let workflow = std::fs::read_to_string(".forgejo/workflows/ci.yml")
        .expect("workflow canônico deve existir");
    assert!(
        !workflow.contains("NIGHTLY_VER"),
        "workflow não pode derivar segunda versão (NIGHTLY_VER): a versão de publicação é o VERSION (gost#87)"
    );
    assert!(
        !workflow.contains("-dev.${DATE_TAG}"),
        "workflow não pode acrescentar sufixo -dev.<data>.<sha> à versão canônica"
    );
}

#[test]
fn deploy_apk_verifica_manifesto_antes_do_upload() {
    let workflow = std::fs::read_to_string(".forgejo/workflows/ci.yml")
        .expect("workflow canônico deve existir");
    let verify_idx = workflow
        .find("verify-apk-version.sh")
        .expect("job deploy-apk deve chamar scripts/verify-apk-version.sh");
    let upload_idx = workflow
        .find("Publish Signed APK to Forgejo Generic Packages")
        .expect("passo de upload do APK deve existir no workflow");
    assert!(
        verify_idx < upload_idx,
        "a verificação artefato x VERSION deve rodar antes do upload do APK"
    );
}

#[test]
fn package_apk_invoca_verificacao() {
    let script = std::fs::read_to_string("scripts/package-apk.sh")
        .expect("scripts/package-apk.sh deve existir");
    assert!(
        script.contains("verify-apk-version.sh"),
        "package-apk.sh deve invocar a verificação de versão canônica para build real"
    );
    assert!(
        !script.contains("android:versionCode=\"1\""),
        "manifesto de contingência não pode carimbar versionCode fixo divergente do contador derivado"
    );
}

/// Cria um `aapt` dublê que responde `dump badging` com o carimbo dado e
/// roda scripts/verify-apk-version.sh contra um APK qualquer (o dublê
/// ignora o conteúdo do arquivo). Devolve a saída do script.
fn run_verify(version_name: &str, version_code: &str) -> Output {
    let dir = tempfile::tempdir().expect("tempdir");
    let stub = dir.path().join("aapt-stub");
    let badging = format!(
        "package: name='in.twolp.mocambo' versionCode='{version_code}' versionName='{version_name}' platformBuildVersionName='14' platformBuildVersionCode='34'"
    );
    let mut file = std::fs::File::create(&stub).expect("criar stub de aapt");
    writeln!(file, "#!/bin/bash").unwrap();
    writeln!(file, "echo \"{badging}\"").unwrap();
    drop(file);
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

    let fake_apk = dir.path().join("fake.apk");
    std::fs::write(&fake_apk, b"PK\x03\x04 fake").unwrap();

    let output = Command::new("bash")
        .arg("scripts/verify-apk-version.sh")
        .arg(&fake_apk)
        .env("AAPT", &stub)
        .output()
        .expect("executar scripts/verify-apk-version.sh");
    output
}

#[test]
fn verify_aceita_carimbo_canonico() {
    let version = repo_version();
    let code = dev_counter(&version);
    let output = run_verify(&version, &code);
    assert!(
        output.status.success(),
        "carimbo idêntico ao VERSION deve passar; stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn verify_rejeita_version_name_divergente() {
    let version = repo_version();
    let code = dev_counter(&version);
    let divergent = format!("{version}-dev.20261214.1df334a");
    let output = run_verify(&divergent, &code);
    assert!(
        !output.status.success(),
        "versionName com sufixo próprio deve falhar no check (gost#87)"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ERR_APK_VERSION_MISMATCH"),
        "falha deve ser ruidosa com código ERR_APK_VERSION_MISMATCH; stderr: {stderr}"
    );
}

#[test]
fn verify_rejeita_version_code_divergente() {
    let version = repo_version();
    let code = dev_counter(&version);
    let wrong_code = (code.parse::<u64>().unwrap() + 1000).to_string();
    let output = run_verify(&version, &wrong_code);
    assert!(
        !output.status.success(),
        "versionCode divergente do contador dev deve falhar no check (gost#87)"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ERR_APK_VERSION_CODE_MISMATCH"),
        "falha deve ser ruidosa com código ERR_APK_VERSION_CODE_MISMATCH; stderr: {stderr}"
    );
}

#[test]
fn verify_script_existe() {
    assert!(
        Path::new("scripts/verify-apk-version.sh").exists(),
        "scripts/verify-apk-version.sh deve existir"
    );
}
