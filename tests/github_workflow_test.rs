//! Contrato da CI no GitHub e da delivery em casa (ticket #99,
//! desenho de 2026-12-20; publicação revista no ticket #139, decisão
//! da dona de 2026-12-25) — ver `docs/dev/ci-github-e-delivery.md`.
//!
//! Trava o desenho: tudo roda no GitHub (checks E builds) num
//! workflow único, `.forgejo/workflows` não existe mais, os artefatos
//! são nomeados pela VERSION canônica e a CI publica o pacote
//! genérico na forja pelo molde do Lauda (pacote + notify OIDC +
//! bump depois da publicação) — quem entrega segue sendo o
//! Kombinat, sob despacho do Gossnab. A cláusula antiga de "a CI
//! não publica nada" (gossnab#111) foi revogada pela decisão de
//! 2026-12-25 nos repos cafofo e mandu.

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
        // A esteira de publicação do molde do Lauda (ticket #139).
        "publish:",
        "notify:",
        "version-bump:",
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
        "cafofo-multiarch-${{ steps.meta.outputs.version }}",
        "cafofo-apk-${{ steps.meta.outputs.version }}",
        "cafofo-site-${{ steps.meta.outputs.version }}",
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
fn workflow_publica_pelo_molde_do_lauda_sem_vazar_casa() {
    // Decisão da dona (2026-12-25, ticket #139): a CI publica o
    // pacote genérico na forja pelo molde do Lauda — a cláusula do
    // gossnab#111 ("a CI não publica nada") está revogada neste
    // repo. O que segue proibido é o que vaza casa ou atalha a
    // entrega: push de imagem, token de Cloudflare, o segredo de
    // webhook aposentado pelo OIDC, credencial de registro em
    // arquivo e o dispatch legado pra Banca.
    let w = workflow();
    for proibido in [
        "GIT_2LP_TOKEN",
        "CLOUDFLARE_API_TOKEN",
        "docker push",
        "notify-banca",
        "credentials.toml",
        "GOSSNAB_GITHUB_WEBHOOK_SECRET",
    ] {
        assert!(
            !w.contains(proibido),
            "workflow não deve conter '{proibido}': a publicação é pelo \
             molde do Lauda (pacote + notify OIDC, ticket #139) e quem \
             entrega é o Kombinat"
        );
    }
    // E o molde está inteiro: job publish a jusante dos builds, com
    // upload via cccp e as coordenadas da forja por variáveis do
    // repo (desacoplamento: sem elas, o passo pula como verde).
    let publish = bloco_job(&w, "publish:", Some("notify:"));
    assert!(
        publish.contains("needs: [build-multiarch, build-apk]"),
        "publish depende dos dois builds de artefato"
    );
    assert!(
        publish.contains("cccp package upload"),
        "publish sobe os artefatos pros pacotes genéricos da forja via cccp"
    );
    assert!(
        publish.contains("vars.FORGE_URL") && publish.contains("vars.FORGE_REPO"),
        "as coordenadas da forja vêm de variáveis do repo (desacoplamento)"
    );
    assert!(
        publish.contains("descriptor-cafofo"),
        "publish emite os descritores dos artefatos pro manifesto do notify"
    );
}

#[test]
fn workflow_tem_notify_oidc_do_molde() {
    // O molde que o antigo teste esperava pousou: é o notify OIDC
    // do gossnab#119/#120 (o segredo HMAC do #112 foi aposentado
    // antes de nascer). O job monta o ci-manifest dos descritores,
    // publica na release latest e chama o receptor ci_ready com o
    // token OIDC efêmero do próprio run.
    let w = workflow();
    let notify = bloco_job(&w, "notify:", Some("version-bump:"));
    assert!(
        notify.contains("needs: [publish]"),
        "notify depende do publish (o manifesto descreve o pacote publicado)"
    );
    assert!(
        notify.contains("webhooks/github") && notify.contains("ci_ready"),
        "notify chama o receptor ci_ready do Gossnab"
    );
    assert!(
        notify.contains("id-token: write"),
        "notify pede o token OIDC do run (sem segredo compartilhado)"
    );
    assert!(
        notify.contains("vars.GOSSNAB_URL") && notify.contains("vars.GOSSNAB_AUDIENCE"),
        "o destino e a audiência do notify vêm de variáveis do repo"
    );
}

#[test]
fn workflow_bump_depois_da_publicacao() {
    // A guarda anti-fantasma (gossnab#135): a VERSION da main só
    // anda DEPOIS de o pacote da versão atual estar publicado —
    // bump antes da publicação é o mecanismo da versão fantasma.
    let w = workflow();
    let bump = bloco_job(&w, "version-bump:", None);
    assert!(
        bump.contains("needs: [publish]"),
        "version-bump depende do publish, nunca do test sozinho"
    );
    assert!(
        bump.contains("cccp gen-version"),
        "o bump calcula a versão pela regra do cccp"
    );
    assert!(
        bump.contains("[skip ci]"),
        "o merge do bump carrega [skip ci] pra cadeia de bumps terminar nele"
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
