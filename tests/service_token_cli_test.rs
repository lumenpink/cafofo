use std::process::{Command, Output};
use tempfile::TempDir;

fn run_cli(temp: &TempDir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_cafofo"))
        .args(args)
        .env("CAFOFO_DATA_DIR", temp.path().join("storage"))
        .env("CAFOFO_DB_PATH", temp.path().join("cafofo.db"))
        .output()
        .expect("binário do cafofo deve executar")
}

#[test]
fn test_cli_requires_explicit_user() {
    let temp = TempDir::new().unwrap();

    for args in [
        vec!["create-service-token", "--name", "x", "--scope", "rw"],
        vec!["list-service-tokens"],
        vec!["revoke-service-token", "--id", "abc"],
    ] {
        let out = run_cli(&temp, &args);
        assert!(
            !out.status.success(),
            "{args:?} sem --user deve falhar, stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("--user"),
            "{args:?} deve explicar que --user é obrigatório: {stderr}"
        );
    }

    // Nenhum token pode ter sido criado pelo caminho sem --user.
    let out = run_cli(&temp, &["list-service-tokens", "--user", "blau"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");
}

#[test]
fn test_cli_with_explicit_user_still_works() {
    let temp = TempDir::new().unwrap();

    let out = run_cli(
        &temp,
        &[
            "create-service-token",
            "--user",
            "lumen",
            "--name",
            "blau-rw",
            "--scope",
            "rw",
        ],
    );
    assert!(
        out.status.success(),
        "create com --user: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let created: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("create deve imprimir JSON");
    assert_eq!(created["user_id"], "lumen");
    assert_eq!(created["scope"], "rw");
    let id = created["id"].as_str().unwrap().to_string();

    let out = run_cli(&temp, &["list-service-tokens", "--user", "lumen"]);
    assert!(out.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let out = run_cli(
        &temp,
        &["revoke-service-token", "--user", "lumen", "--id", &id],
    );
    assert!(
        out.status.success(),
        "revoke com --user: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}
