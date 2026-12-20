//! Contrato da CI no GitHub e da delivery em casa (ticket #99,
//! desenho de 2026-12-20) — ver `docs/dev/ci-github-e-delivery.md`.
//!
//! Trava o desenho novo: tudo roda no GitHub (checks E builds) num
//! workflow único, `.forgejo/workflows` não existe mais, os artefatos
//! são nomeados pela VERSION canônica e o workflow não publica nada
//! nem usa segredo de casa — quem entrega é o Kombinat, sob despacho
//! do Gossnab.

use std::fs;
use std::path::Path;

fn workflow() -> String {
    fs::read_to_string(".github/workflows/ci.yml")
        .expect(".github/workflows/ci.yml deve existir (workflow único do ticket #99)")
}

fn bloco_job<'a>(workflow: &'a str, job: &str, proximo: Option<&str>) -> &'a str {
    let resto = workflow
        .split(job)
        .nth(1)
        .unwrap_or_else(|| panic!("job {job} ausente no workflow"));
    match proximo {
        Some(p) => resto.split(p).next().expect("bloco do job deve existir"),
        None => resto,
    }
}

#[test]
fn workflow_da_forja_nao_existe_mais() {
    assert!(
        !Path::new(".forgejo/workflows/ci.yml").exists(),
        ".forgejo/workflows/ci.yml foi aposentado no ticket #99: nenhum job roda em casa"
    );
}

#[test]
fn workflow_tem_os_quatro_jobs() {
    let w = workflow();
    for job in [
        "test:",
        "build-multiarch:",
        "build-apk:",
        "build-container:",
    ] {
        assert!(w.contains(job), "workflow deve declarar o job {job}");
    }
}

#[test]
fn todos_os_jobs_tem_guarda_de_server_url() {
    let w = workflow();
    let guardas = w
        .matches("if: github.server_url == 'https://github.com'")
        .count();
    assert!(
        guardas >= 4,
        "cada job precisa da guarda contra o fallback da Forgejo (achadas {guardas})"
    );
}

#[test]
fn workflow_usa_imagens_hermeticas_do_ghcr() {
    let w = workflow();
    for imagem in [
        "ghcr.io/lumenpink/gost-ci-cross:latest",
        "ghcr.io/lumenpink/gost-ci-flutter:latest",
    ] {
        assert!(w.contains(imagem), "workflow deve usar a imagem {imagem}");
    }
    assert!(
        !w.contains("gambi.2lp.in/lumen/gost-ci-"),
        "workflow não deve apontar pro registro local da Gambi"
    );
}

#[test]
fn workflow_contem_os_checks() {
    let w = workflow();
    for comando in [
        "cargo fmt --check",
        "cargo clippy --all-targets -- -D warnings",
        "cargo test --all-targets",
        "cccp check --strict",
    ] {
        assert!(w.contains(comando), "workflow sem o check: {comando}");
    }
}

#[test]
fn workflow_registra_safe_directory_pro_git_do_conteiner() {
    assert!(
        workflow().contains("git config --global --add safe.directory \"$GITHUB_WORKSPACE\""),
        "job em contêiner precisa registrar o safe.directory após o checkout"
    );
}

#[test]
fn workflow_configura_registro_nos_dois_cargo_homes() {
    // Armadilha do quati#26: em job de contêiner o GitHub força
    // HOME=/github/home, mas a imagem gost-ci fixa CARGO_HOME=/root/.cargo.
    let w = workflow();
    assert!(
        w.contains("\"$HOME/.cargo/config.toml\""),
        "workflow deve gravar a config do registro em $HOME/.cargo"
    );
    assert!(
        w.contains("${CARGO_HOME:-$HOME/.cargo}/config.toml"),
        "workflow deve gravar a config do registro também em $CARGO_HOME"
    );
}

#[test]
fn workflow_nao_traz_o_par_de_no_proxy_que_o_github_rejeita() {
    let w = workflow();
    assert!(
        !(w.contains("no_proxy") && w.contains("NO_PROXY")),
        "no_proxy e NO_PROXY juntos no mesmo env invalidam o workflow no GitHub"
    );
}

#[test]
fn builds_so_rodam_em_main_e_tags() {
    let w = workflow();
    assert!(
        w.contains("github.ref == 'refs/heads/main'"),
        "jobs de build devem ser condicionados à main"
    );
    assert!(
        w.contains("startsWith(github.ref, 'refs/tags/v')"),
        "jobs de build devem ser condicionados às tags v*"
    );
}

#[test]
fn versao_vem_do_version_sem_sufixo() {
    let w = workflow();
    assert!(
        w.contains("cat VERSION"),
        "a versão de publicação deve ser lida do arquivo VERSION"
    );
    assert!(
        !w.contains("NIGHTLY_VER"),
        "workflow não pode derivar segunda versão (gost#87)"
    );
    assert!(
        !w.contains("-dev.${DATE_TAG}"),
        "workflow não pode acrescentar sufixo -dev.<data>.<sha> à canônica (gost#87)"
    );
}

#[test]
fn artefatos_nomeados_pela_versao_canonica() {
    let w = workflow();
    assert!(
        w.contains("actions/upload-artifact"),
        "os builds devem subir os produtos como artefatos do Actions"
    );
    for nome in [
        "mocambo-multiarch-${{ steps.meta.outputs.version }}",
        "mocambo-apk-${{ steps.meta.outputs.version }}",
        "mocambo-site-${{ steps.meta.outputs.version }}",
    ] {
        assert!(w.contains(nome), "artefato nomeado pela canônica: {nome}");
    }
}

#[test]
fn build_multiarch_preserva_o_empacotamento() {
    let w = workflow();
    let bloco = bloco_job(&w, "build-multiarch:", Some("build-apk:"));
    for trecho in [
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "x86_64-pc-windows-gnu",
        "dist/packages",
        "generate-manifest",
        "SHA256SUMS",
    ] {
        assert!(
            bloco.contains(trecho),
            "build-multiarch deve preservar o empacotamento: {trecho}"
        );
    }
}

#[test]
fn build_apk_roda_o_gate_canonico_antes_de_subir_o_artefato() {
    let w = workflow();
    let bloco = bloco_job(&w, "build-apk:", Some("build-container:"));
    let verify_idx = bloco
        .find("verify-apk-version.sh")
        .expect("build-apk deve chamar scripts/verify-apk-version.sh (gost#87)");
    let upload_idx = bloco
        .find("Upload APK Artifact")
        .expect("passo de upload do artefato do APK deve existir no build-apk");
    assert!(
        verify_idx < upload_idx,
        "a verificação artefato x VERSION deve rodar antes de subir o artefato do APK"
    );
    assert!(
        bloco.contains("10485760"),
        "build-apk deve validar o tamanho mínimo de 10MB do APK"
    );
}

#[test]
fn build_container_so_constroi_sem_push() {
    let w = workflow();
    let bloco = bloco_job(&w, "build-container:", None);
    assert!(
        bloco.contains("docker build"),
        "build-container deve construir a imagem do serviço"
    );
    assert!(
        !bloco.contains("docker push"),
        "build-container não empurra a imagem: o destino dela é a pendência \
         de contrato de entrega (docs/dev/ci-github-e-delivery.md)"
    );
}

#[test]
fn workflow_nao_publica_nem_usa_segredos_de_casa() {
    let w = workflow();
    for proibido in [
        "secrets.",
        "GAMBI_2LP_IN_TOKEN",
        "GIT_2LP_TOKEN",
        "CLOUDFLARE_API_TOKEN",
        "cccp package upload",
        "docker push",
        "notify-banca",
        "credentials.toml",
    ] {
        assert!(
            !w.contains(proibido),
            "workflow não deve conter '{proibido}': a CI não publica e não \
             regrava nada na forja (gossnab#111); quem entrega é o Kombinat"
        );
    }
}

#[test]
fn workflow_ainda_nao_tem_notify_molde_pendente() {
    // O job notify é o molde do gossnab#112, ainda aberto. Enquanto o
    // molde não existe, o workflow não improvisa webhook próprio —
    // este teste cai de propósito quando o #112 pousar e o notify
    // entrar pelo molde.
    let w = workflow();
    assert!(
        !w.contains("webhooks/github"),
        "sem notify improvisado: o molde é o gossnab#112 (pendente)"
    );
    assert!(
        !w.contains("GOSSNAB_GITHUB_WEBHOOK_SECRET"),
        "o segredo de notificação entra junto do molde do gossnab#112"
    );
}

#[test]
fn build_apk_nao_assina_release_na_ci() {
    // Ticket #103: a assinatura de release mora na delivery (Kombinat,
    // kombinat#75), não na CI. O passo de build do APK não pode
    // anunciar assinatura, e o workflow não pode referenciar keystore
    // nem segredo de assinatura — a chave da fábrica nunca sai de casa.
    let w = workflow();
    let bloco = bloco_job(&w, "build-apk:", Some("build-container:"));
    assert!(
        !bloco.contains("Compile and Sign"),
        "o passo de build do APK não assina release na CI (assinatura é na delivery, kombinat#75)"
    );
    assert!(
        bloco.contains("delivery"),
        "o build-apk deve declarar que a assinatura de release acontece na delivery"
    );
    for proibido in ["keystore", "in_twolp_release", "KEYSTORE"] {
        assert!(
            !w.contains(proibido),
            "workflow não deve conter '{proibido}': a keystore da fábrica nunca sai de casa (ticket #103)"
        );
    }
}
