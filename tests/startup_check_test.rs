//! Fase 7 do #132: os três mutantes sobreviventes da varredura de
//! mutação moram em caminhos de startup que nenhum teste exercitava —
//! a checagem destacada (`startup_check_async`), a decisão do texto do
//! aviso (`aviso_atualizacao`) e o `main` do binário FUSE. Cada teste
//! abaixo fixa um deles pelo comportamento observável.

use std::time::{Duration, Instant};

/// Mutante morto: `replace startup_check_async with ()`.
/// Com a config padrão (auto_check ligado), XDG apontado pra um
/// diretório temporário e a base de atualizações servida de um espelho
/// local `file://`, a checagem destacada precisa buscar o manifesto e
/// gravar o estado (`update_check.json`) com a versão do manifesto.
/// Se o corpo da função sumir, nenhum estado é gravado e o teste
/// estoura o prazo.
#[test]
fn startup_check_async_executa_a_checagem_e_grava_o_estado() {
    let dir = std::env::temp_dir().join(format!("cafofo-startup-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config_home = dir.join("config");
    let state_home = dir.join("state");
    let base = dir.join("banca");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(
        base.join("stable.json"),
        r#"{"schema_version":1,"project":"cafofo","channel":"stable","version":"999.0.0","published_at":"2026-12-23T00:00:00Z","artifacts":[]}"#,
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &config_home);
    std::env::set_var("XDG_STATE_HOME", &state_home);
    std::env::set_var(
        "CAFOFO_UPDATE_BASE_URL",
        format!("file://{}", base.display()),
    );

    cafofo::updater::startup_check_async();

    let state = state_home.join("cafofo").join("update_check.json");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut raw = String::new();
    while Instant::now() < deadline {
        if let Ok(s) = std::fs::read_to_string(&state) {
            raw = s;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        raw.contains("999.0.0"),
        "estado da checagem devia registrar a versão do manifesto: {raw}"
    );
    assert!(
        raw.contains("\"update_available\": true") || raw.contains("\"update_available\":true"),
        "update_available devia ser true: {raw}"
    );
}

/// Mutante morto: `delete match arm Ok(UpdateOutcome::Updated{..})`.
/// Aplicado em segundo plano, o aviso confirma a versão nova; nos
/// demais desfechos, anuncia a disponibilidade.
#[test]
fn aviso_atualizacao_distingue_aplicado_de_disponivel() {
    use cafofo::updater::{aviso_atualizacao, UpdateOutcome};
    use std::path::PathBuf;

    let aplicado = aviso_atualizacao(
        Some(&UpdateOutcome::Updated {
            version: "9.9.9".to_string(),
            backup: PathBuf::from("/tmp/backup"),
        }),
        "9.9.9",
    );
    assert!(
        aplicado.contains("atualizado para 9.9.9"),
        "aviso de aplicado: {aplicado}"
    );

    let ja_atual = aviso_atualizacao(
        Some(&UpdateOutcome::AlreadyCurrent {
            version: "9.9.9".to_string(),
        }),
        "9.9.9",
    );
    assert!(
        ja_atual.contains("atualização 9.9.9 disponível"),
        "aviso de disponível: {ja_atual}"
    );

    let sem_update = aviso_atualizacao(None, "9.9.9");
    assert!(
        sem_update.contains("atualização 9.9.9 disponível"),
        "aviso sem auto_update: {sem_update}"
    );
}
