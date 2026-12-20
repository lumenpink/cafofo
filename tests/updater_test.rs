//! #12 (segunda fatia): manifesto da Banca v1, `check-update`,
//! `update` atômico com sha256/backup/rollback e estado XDG.
//! Tudo hermético: manifesto e artefato vêm de fixture em disco
//! (`file://`), nunca da Banca ao vivo.

use mocambo::updater::{
    build_manifest, check_update, compare_versions, install_path, install_update, manifest_url,
    sha256_hex, verify_artifact, Artifact, CheckRequest, Manifest, UpdateCheck,
};
use mocambo::user_config::{Channel, UserConfig};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

const NOW: u64 = 1_767_000_000;

fn manifest_json(version: &str, sha: &str, size: usize) -> String {
    format!(
        r#"{{
  "schema_version": 1,
  "project": "mocambo",
  "channel": "stable",
  "version": "{version}",
  "published_at": "2026-12-13T18:00:00Z",
  "artifacts": [
    {{
      "platform": "linux-amd64",
      "name": "mocambo-{version}-linux-amd64",
      "url": "stable/mocambo-{version}-linux-amd64",
      "sha256": "{sha}",
      "size": {size}
    }}
  ]
}}"#
    )
}

/// Diretório "Banca" local: `stable.json` + artefato binário falso.
fn banca_fixture(script: &str, version: &str) -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    let bytes = script.as_bytes();
    std::fs::create_dir_all(dir.path().join("stable")).unwrap();
    std::fs::write(
        dir.path()
            .join(format!("stable/mocambo-{version}-linux-amd64")),
        bytes,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("stable.json"),
        manifest_json(version, &sha256_hex(bytes), bytes.len()),
    )
    .unwrap();
    let base = format!("file://{}", dir.path().display());
    (dir, base)
}

fn request(base: &str, config: &UserConfig, state: &Path) -> CheckRequest {
    CheckRequest {
        base_url: base.to_string(),
        channel: Channel::Stable,
        force: false,
        current_version: "0.3.0".to_string(),
        config: config.clone(),
        state_path: state.to_path_buf(),
        now_unix: NOW,
    }
}

#[test]
fn test_manifesto_parse_selecao_e_schema() {
    let m = Manifest::parse(&manifest_json("1.2.3", "ab", 42)).unwrap();
    assert_eq!(m.version, "1.2.3");
    assert_eq!(m.channel, Channel::Stable);
    let art = m.artifact_for("linux-amd64").unwrap();
    assert_eq!(art.size, 42);
    assert!(m.artifact_for("windows-amd64").is_none());

    // schema_version desconhecido é recusado, não ignorado.
    let bad =
        manifest_json("1.2.3", "ab", 42).replace("\"schema_version\": 1", "\"schema_version\": 99");
    assert!(Manifest::parse(&bad).is_err());
    assert!(Manifest::parse("não é json").is_err());
}

#[test]
fn test_comparacao_de_versoes() {
    assert_eq!(compare_versions("0.3.0", "0.3.0"), Ordering::Equal);
    assert_eq!(compare_versions("0.3.1", "0.3.0"), Ordering::Greater);
    assert_eq!(compare_versions("0.10.0", "0.9.9"), Ordering::Greater);
    // dev ordena antes da release do mesmo núcleo; entre devs, pelo n.
    assert_eq!(compare_versions("0.3.0-dev.107", "0.3.0"), Ordering::Less);
    assert_eq!(
        compare_versions("0.3.0-dev.108", "0.3.0-dev.107"),
        Ordering::Greater
    );
    // metadado de build é ignorado.
    assert_eq!(
        compare_versions("0.3.0-dev.107+20261206.bb6dd59", "0.3.0-dev.107"),
        Ordering::Equal
    );
}

#[test]
fn test_url_do_manifesto_e_sha() {
    assert_eq!(
        manifest_url("https://banca.2lp.in/downloads/mocambo/", Channel::Nightly),
        "https://banca.2lp.in/downloads/mocambo/nightly.json"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn test_check_update_grava_estado() {
    let (_banca, base) = banca_fixture("#!/bin/sh\necho novo\n", "9.9.9");
    let state_dir = TempDir::new().unwrap();
    let state = state_dir.path().join("mocambo/update_check.json");
    let config = UserConfig::default();

    let check = check_update(&request(&base, &config, &state)).unwrap();
    assert!(check.update_available);
    assert_eq!(check.latest_version.as_deref(), Some("9.9.9"));
    assert_eq!(check.checked_at_unix, NOW);
    assert!(!check.pinned);

    // Estado persistido e relido igual.
    let saved = UpdateCheck::load(&state).unwrap();
    assert_eq!(saved, check);

    // Sem versão mais nova: update_available = false.
    let (_b2, base2) = banca_fixture("#!/bin/sh\necho velho\n", "0.3.0");
    let check2 = check_update(&request(&base2, &config, &state)).unwrap();
    assert!(!check2.update_available);
}

#[test]
fn test_check_update_pinado_bloqueia_sem_force() {
    let (_banca, base) = banca_fixture("#!/bin/sh\necho novo\n", "9.9.9");
    let state_dir = TempDir::new().unwrap();
    let state = state_dir.path().join("update_check.json");
    let config = UserConfig {
        pinned: true,
        pin: Some("0.3.0".to_string()),
        ..UserConfig::default()
    };

    let check = check_update(&request(&base, &config, &state)).unwrap();
    assert!(check.pinned);
    assert!(!check.update_available, "pin silencia update sem --force");

    let mut forced = request(&base, &config, &state);
    forced.force = true;
    let check_forced = check_update(&forced).unwrap();
    assert!(check_forced.update_available);
}

fn artifact_for(bytes: &[u8]) -> Artifact {
    Artifact {
        platform: "linux-amd64".to_string(),
        name: "mocambo-9.9.9-linux-amd64".to_string(),
        url: "stable/mocambo-9.9.9-linux-amd64".to_string(),
        sha256: sha256_hex(bytes),
        size: bytes.len() as u64,
    }
}

#[test]
fn test_verify_artifact_tamanho_e_sha() {
    let bytes = b"binario";
    assert!(verify_artifact(bytes, &artifact_for(bytes)).is_ok());
    assert!(verify_artifact(b"outro!!", &artifact_for(bytes)).is_err());
    let mut wrong_size = artifact_for(bytes);
    wrong_size.size += 1;
    assert!(verify_artifact(bytes, &wrong_size).is_err());
}

#[cfg(unix)]
#[test]
fn test_install_update_backup_e_rollback() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let target = bin_dir.join("mocambo");
    let original = "#!/bin/sh\necho mocambo 0.3.0\n";
    std::fs::write(&target, original).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Sucesso: substitui, deixa backup executável do anterior.
    let novo = "#!/bin/sh\necho mocambo 9.9.9\n";
    let backup = install_update(novo.as_bytes(), &artifact_for(novo.as_bytes()), &target).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), novo);
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
    let mode = std::fs::metadata(&target).unwrap().permissions().mode();
    assert_eq!(mode & 0o111, 0o111, "destino precisa ser executável");

    // Sha divergente: aborta antes de tocar no destino.
    let mut bad = artifact_for(novo.as_bytes());
    bad.sha256 = sha256_hex(b"conteudo diferente");
    assert!(install_update(novo.as_bytes(), &bad, &target).is_err());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), novo);

    // Binário que falha no --version: rollback restaura o anterior.
    let quebrado = "#!/bin/sh\nexit 1\n";
    assert!(install_update(
        quebrado.as_bytes(),
        &artifact_for(quebrado.as_bytes()),
        &target
    )
    .is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        novo,
        "rollback deve restaurar o binário anterior"
    );
}

#[test]
fn test_build_manifest_varre_diretorio() {
    let dir = TempDir::new().unwrap();
    let bytes = b"binario-falso";
    std::fs::write(dir.path().join("mocambo-1.0.0-linux-amd64"), bytes).unwrap();
    std::fs::write(dir.path().join("mocambo-1.0.0-windows-amd64"), bytes).unwrap();
    std::fs::write(dir.path().join("ignorar.txt"), bytes).unwrap();

    let m = build_manifest(
        Channel::Stable,
        "1.0.0",
        dir.path(),
        "https://banca.2lp.in/downloads/mocambo",
        "2026-12-13T18:00:00Z",
    )
    .unwrap();
    assert_eq!(m.artifacts.len(), 2);
    let linux = m.artifact_for("linux-amd64").unwrap();
    assert_eq!(linux.sha256, sha256_hex(bytes));
    assert_eq!(
        linux.url,
        "https://banca.2lp.in/downloads/mocambo/stable/mocambo-1.0.0-linux-amd64"
    );
    // Roundtrip JSON.
    let parsed = Manifest::parse(&m.to_json()).unwrap();
    assert_eq!(parsed.version, "1.0.0");
}

#[test]
fn test_install_path_padrao_e_override() {
    let env: HashMap<String, String> = [("HOME".to_string(), "/home/lumen".to_string())]
        .into_iter()
        .collect();
    assert_eq!(
        install_path(&env),
        PathBuf::from("/home/lumen/.local/bin/mocambo")
    );
    let env2: HashMap<String, String> = [
        ("HOME".to_string(), "/home/lumen".to_string()),
        (
            "MOCAMBO_INSTALL_PATH".to_string(),
            "/tmp/x/mocambo".to_string(),
        ),
    ]
    .into_iter()
    .collect();
    assert_eq!(install_path(&env2), PathBuf::from("/tmp/x/mocambo"));
}

fn run_cli(envs: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_mocambo"));
    cmd.args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[cfg(unix)]
#[test]
fn test_cli_check_update_e_update_com_fixture() {
    use std::os::unix::fs::PermissionsExt;
    let script = "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"mocambo 9.9.9\"; fi\n";
    let (_banca, base) = banca_fixture(script, "9.9.9");
    let home = TempDir::new().unwrap();
    let state_home = home.path().join("state");
    let install = home.path().join("bin/mocambo");
    std::fs::create_dir_all(install.parent().unwrap()).unwrap();
    std::fs::write(&install, "#!/bin/sh\necho velho\n").unwrap();
    std::fs::set_permissions(&install, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_home = home.path().join("cfg");
    let envs: Vec<(&str, &str)> = vec![
        ("HOME", home.path().to_str().unwrap()),
        ("XDG_STATE_HOME", state_home.to_str().unwrap()),
        ("XDG_CONFIG_HOME", cfg_home.to_str().unwrap()),
        ("MOCAMBO_UPDATE_BASE_URL", &base),
        ("MOCAMBO_INSTALL_PATH", install.to_str().unwrap()),
    ];

    let out = run_cli(&envs, &["check-update"]);
    assert!(
        out.status.success(),
        "check-update falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("9.9.9"), "saída: {stdout}");
    assert!(
        state_home.join("mocambo/update_check.json").exists(),
        "update_check.json deve ser gravado no XDG state"
    );

    let out = run_cli(&envs, &["update"]);
    assert!(
        out.status.success(),
        "update falhou: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(std::fs::read_to_string(&install).unwrap(), script);
    assert!(
        install.with_file_name("mocambo.bak").exists(),
        "backup do binário anterior deve existir"
    );

    // Segunda vez: já está na última versão.
    let out = run_cli(&envs, &["update"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("atualizado"));
}

#[cfg(unix)]
#[test]
fn test_cli_update_pinado_recusa() {
    let script = "#!/bin/sh\necho novo\n";
    let (_banca, base) = banca_fixture(script, "9.9.9");
    let home = TempDir::new().unwrap();
    let cfg_home = home.path().join("cfg");
    std::fs::create_dir_all(cfg_home.join("mocambo")).unwrap();
    std::fs::write(
        cfg_home.join("mocambo/config.toml"),
        "pinned = true\npin = \"0.3.0\"\n",
    )
    .unwrap();
    let install = home.path().join("mocambo");
    std::fs::write(&install, "original").unwrap();

    let envs: Vec<(&str, &str)> = vec![
        ("HOME", home.path().to_str().unwrap()),
        ("XDG_CONFIG_HOME", cfg_home.to_str().unwrap()),
        ("MOCAMBO_UPDATE_BASE_URL", &base),
        ("MOCAMBO_INSTALL_PATH", install.to_str().unwrap()),
    ];
    let out = run_cli(&envs, &["update"]);
    assert!(!out.status.success(), "pin deve bloquear o update");
    assert_eq!(std::fs::read_to_string(&install).unwrap(), "original");

    let out = run_cli(&envs, &["update", "--force"]);
    assert!(
        out.status.success(),
        "--force deve furar o pin: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
