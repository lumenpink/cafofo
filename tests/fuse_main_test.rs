//! Fase 7 do #132: mutante sobrevivente `replace main with ()` em
//! src/bin/cafofo-fuse.rs. Sem argumentos, o binário real mostra o uso
//! e sai com código 2; um `main` vazio sairia 0 em silêncio.

#[test]
fn fuse_sem_argumentos_mostra_uso_e_sai_com_codigo_2() {
    // O binário só é construído com a feature `fuse` (desligada por
    // padrão); sem ela, CARGO_BIN_EXE aponta pra um caminho inexistente
    // e o teste se abstém. Com a feature, ele morde — prova no laudo.
    let bin = env!("CARGO_BIN_EXE_cafofo-fuse");
    if !std::path::Path::new(bin).exists() {
        eprintln!("cafofo-fuse não construído (feature fuse desligada); teste pulado");
        return;
    }
    let out = std::process::Command::new(bin).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("uso:"),
        "stderr devia trazer o uso: {stderr}"
    );
}
