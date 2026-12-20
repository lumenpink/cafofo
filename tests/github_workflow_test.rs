//! Contrato do espelho de checks no GitHub (ticket #92, onda 2 da CI
//! externa) — ver `docs/dev/ci-e-espelho-github.md`.
//!
//! Trava a equivalência entre o workflow canônico
//! (`.forgejo/workflows/ci.yml`) e o espelho
//! (`.github/workflows/ci.yml`): o espelho contém só os checks do job
//! `test`, na imagem hermética vinda do GHCR, com a guarda de
//! `server_url`, sem segredos e sem nenhum passo de publicação ou CD.

use std::fs;

fn canonico() -> String {
    fs::read_to_string(".forgejo/workflows/ci.yml").expect(".forgejo/workflows/ci.yml deve existir")
}

fn espelho() -> String {
    fs::read_to_string(".github/workflows/ci.yml")
        .expect(".github/workflows/ci.yml deve existir (espelho de checks do ticket #92)")
}

#[test]
fn espelho_usa_imagem_hermetica_do_ghcr() {
    let espelho = espelho();
    assert!(
        espelho.contains("ghcr.io/lumenpink/gost-ci-cross:latest"),
        "espelho deve usar a imagem gost-ci-cross do GHCR"
    );
    assert!(
        !espelho.contains("gambi.2lp.in/lumen/gost-ci-cross"),
        "espelho não deve apontar pro registro local da Gambi"
    );
}

#[test]
fn canonico_usa_imagens_hermeticas_do_ghcr() {
    let canonico = canonico();
    for imagem in [
        "ghcr.io/lumenpink/gost-ci-cross:latest",
        "ghcr.io/lumenpink/gost-ci-flutter:latest",
    ] {
        assert!(
            canonico.contains(imagem),
            "workflow canônico deve ler a imagem {imagem} do GHCR"
        );
    }
    assert!(
        !canonico.contains("gambi.2lp.in/lumen/gost-ci-"),
        "workflow canônico não deve apontar pro registro local da Gambi"
    );
}

#[test]
fn espelho_tem_guarda_de_server_url() {
    assert!(
        espelho().contains("if: github.server_url == 'https://github.com'"),
        "job do espelho precisa da guarda contra o fallback da Forgejo"
    );
}

#[test]
fn espelho_registra_safe_directory_pro_git_do_conteiner() {
    assert!(
        espelho().contains("git config --global --add safe.directory \"$GITHUB_WORKSPACE\""),
        "job em contêiner precisa registrar o safe.directory após o checkout"
    );
}

#[test]
fn espelho_contem_so_os_checks_do_canonico() {
    let espelho = espelho();
    let canonico = canonico();
    for comando in [
        "cargo fmt --check",
        "cargo clippy --all-targets -- -D warnings",
        "cargo test --all-targets",
        "cccp check --strict",
    ] {
        assert!(
            canonico.contains(comando),
            "workflow canônico deve conter o check: {comando}"
        );
        assert!(espelho.contains(comando), "espelho sem o check: {comando}");
    }
}

#[test]
fn espelho_nao_publica_nem_usa_segredos() {
    let espelho = espelho();
    for proibido in [
        "secrets.",
        "GAMBI_2LP_IN_TOKEN",
        "CLOUDFLARE_API_TOKEN",
        "deploy-banca",
        "deploy-apk",
        "build-and-deploy-docker",
        "cccp package upload",
        "docker push",
        "notify-banca",
    ] {
        assert!(
            !espelho.contains(proibido),
            "espelho não deve conter '{proibido}': publish/CD é exclusivo do canônico"
        );
    }
    assert!(
        canonico().contains("cccp package upload"),
        "o publish continua no workflow canônico"
    );
}

#[test]
fn espelho_configura_registro_nos_dois_cargo_homes() {
    // Armadilha do quati#26: em job de contêiner o GitHub força
    // HOME=/github/home, mas a imagem gost-ci fixa CARGO_HOME=/root/.cargo.
    // O passo do registro precisa gravar a config nos dois lugares, senão
    // o cargo não enxerga o índice do registro gambi.
    let espelho = espelho();
    assert!(
        espelho.contains("\"$HOME/.cargo/config.toml\""),
        "espelho deve gravar a config do registro em $HOME/.cargo"
    );
    assert!(
        espelho.contains("${CARGO_HOME:-$HOME/.cargo}/config.toml"),
        "espelho deve gravar a config do registro também em $CARGO_HOME"
    );
}

#[test]
fn espelho_nao_traz_o_par_de_no_proxy_que_o_github_rejeita() {
    let espelho = espelho();
    assert!(
        !(espelho.contains("no_proxy") && espelho.contains("NO_PROXY")),
        "no_proxy e NO_PROXY juntos no mesmo env invalidam o workflow no GitHub"
    );
}
