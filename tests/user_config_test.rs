//! #12 (fatia XDG): caminhos OpenDesktop, config.toml, precedência de
//! canal, pin e CLI `mocambo config ...`.

use mocambo::user_config::{config_path, effective_channel, state_path, Channel, UserConfig};
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn test_caminhos_xdg_com_fallback_e_relativo_ignorado() {
    let e = env(&[
        ("HOME", "/home/lumen"),
        ("XDG_CONFIG_HOME", "/home/lumen/.config-xdg"),
        ("XDG_STATE_HOME", "/home/lumen/.state-xdg"),
    ]);
    assert_eq!(
        config_path(&e),
        PathBuf::from("/home/lumen/.config-xdg/mocambo/config.toml")
    );
    assert_eq!(
        state_path(&e),
        PathBuf::from("/home/lumen/.state-xdg/mocambo/update_check.json")
    );

    let e = env(&[("HOME", "/home/lumen")]);
    assert_eq!(
        config_path(&e),
        PathBuf::from("/home/lumen/.config/mocambo/config.toml")
    );
    assert_eq!(
        state_path(&e),
        PathBuf::from("/home/lumen/.local/state/mocambo/update_check.json")
    );

    // XDG relativo é inválido pela especificação: cai no fallback.
    let e = env(&[("HOME", "/home/lumen"), ("XDG_CONFIG_HOME", "relativo")]);
    assert_eq!(
        config_path(&e),
        PathBuf::from("/home/lumen/.config/mocambo/config.toml")
    );
}

#[test]
fn test_roundtrip_toml_e_padroes() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("mocambo/config.toml");

    let loaded = UserConfig::load(&path).unwrap();
    assert_eq!(loaded.channel, Channel::Stable);
    assert!(!loaded.pinned);
    assert!(loaded.auto_check);
    assert_eq!(loaded.check_interval_hours, 24);
    assert!(!loaded.auto_update, "auto_update nasce desligado");

    let mut cfg = loaded;
    cfg.channel = Channel::Nightly;
    cfg.pin = Some("0.3.0".to_string());
    cfg.auto_update = true;
    cfg.save(&path).unwrap();

    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("channel = \"nightly\""), "{raw}");
    let reloaded = UserConfig::load(&path).unwrap();
    assert_eq!(reloaded, cfg);
    assert!(reloaded.is_pinned());
    assert!(reloaded.updates_blocked(false));
    assert!(!reloaded.updates_blocked(true), "--force destrava");
}

#[test]
fn test_config_invalida_erro_sem_sobrescrever() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("config.toml");
    std::fs::write(&path, "channel = \"beta\"\n").unwrap();
    assert!(UserConfig::load(&path).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "channel = \"beta\"\n"
    );
}

#[test]
fn test_precedencia_de_canal() {
    let cfg = UserConfig {
        channel: Channel::Nightly,
        ..UserConfig::default()
    };
    // flag > env > config > stable
    assert_eq!(
        effective_channel(Some(Channel::Stable), Some("nightly"), &cfg),
        Channel::Stable
    );
    assert_eq!(
        effective_channel(None, Some("stable"), &cfg),
        Channel::Stable
    );
    assert_eq!(effective_channel(None, None, &cfg), Channel::Nightly);
    assert_eq!(
        effective_channel(None, Some("lixo"), &UserConfig::default()),
        Channel::Stable
    );
}

#[test]
fn test_cli_config_ponta_a_ponta() {
    let temp = TempDir::new().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mocambo"))
            .arg("config")
            .args(args)
            .env("HOME", temp.path())
            .env("XDG_CONFIG_HOME", temp.path().join("xdg-config"))
            .env("XDG_STATE_HOME", temp.path().join("xdg-state"))
            .output()
            .expect("spawn mocambo config");
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    let (ok, stdout, _) = run(&["show"]);
    assert!(ok);
    assert!(stdout.contains("channel = \"stable\""), "{stdout}");
    assert!(
        stdout.contains("xdg-config/mocambo/config.toml"),
        "{stdout}"
    );

    let (ok, _, _) = run(&["set-channel", "nightly"]);
    assert!(ok);
    let (ok, stdout, _) = run(&["get", "channel"]);
    assert!(ok);
    assert_eq!(stdout.trim(), "nightly");

    let (ok, _, _) = run(&["pin", "0.3.0"]);
    assert!(ok);
    let (ok, stdout, _) = run(&["get", "pin"]);
    assert!(ok);
    assert_eq!(stdout.trim(), "0.3.0");
    let (ok, _, _) = run(&["unpin"]);
    assert!(ok);
    let (ok, stdout, _) = run(&["get", "pinned"]);
    assert!(ok);
    assert_eq!(stdout.trim(), "false");

    let (ok, _, _) = run(&["set-auto-check", "false"]);
    assert!(ok);
    let (ok, stdout, _) = run(&["get", "auto_check"]);
    assert!(ok);
    assert_eq!(stdout.trim(), "false");

    let (ok, _, stderr) = run(&["set-channel", "beta"]);
    assert!(!ok, "canal inválido deve falhar");
    assert!(!stderr.is_empty());

    // Arquivo gravado no caminho XDG, nada no HOME direto.
    assert!(temp.path().join("xdg-config/mocambo/config.toml").is_file());
}
