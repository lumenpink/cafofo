//! Configuração OIDC via ambiente (#115): URL vazia desliga a
//! porta; TTL inválido ou zero cai no padrão de 60s.
//!
//! Teste único de propósito: variáveis de ambiente são globais ao
//! processo, e os casos rodam em sequência dentro dele.

use cafofo::config::Config;

#[test]
fn test_config_oidc_via_env() {
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("CAFOFO_DATA_DIR", tmp.path());
    std::env::set_var("CAFOFO_DB_PATH", tmp.path().join("cafofo.db"));

    // URL ausente, vazia ou só espaços: porta desligada.
    std::env::remove_var("CAFOFO_OIDC_USERINFO_URL");
    assert!(Config::from_env().oidc_userinfo_url.is_none());
    std::env::set_var("CAFOFO_OIDC_USERINFO_URL", "");
    assert!(Config::from_env().oidc_userinfo_url.is_none());
    std::env::set_var("CAFOFO_OIDC_USERINFO_URL", "   ");
    assert!(Config::from_env().oidc_userinfo_url.is_none());

    // URL presente: vale, aparada.
    std::env::set_var("CAFOFO_OIDC_USERINFO_URL", " http://127.0.0.1:9/userinfo ");
    assert_eq!(
        Config::from_env().oidc_userinfo_url.as_deref(),
        Some("http://127.0.0.1:9/userinfo")
    );

    // TTL: zero, lixo ou ausente cai no padrão; valor válido vale.
    std::env::set_var("CAFOFO_OIDC_CACHE_TTL_SECS", "0");
    assert_eq!(Config::from_env().oidc_cache_ttl_secs, 60);
    std::env::set_var("CAFOFO_OIDC_CACHE_TTL_SECS", "5");
    assert_eq!(Config::from_env().oidc_cache_ttl_secs, 5);
    std::env::set_var("CAFOFO_OIDC_CACHE_TTL_SECS", "abc");
    assert_eq!(Config::from_env().oidc_cache_ttl_secs, 60);
    std::env::remove_var("CAFOFO_OIDC_CACHE_TTL_SECS");
    assert_eq!(Config::from_env().oidc_cache_ttl_secs, 60);

    std::env::remove_var("CAFOFO_OIDC_USERINFO_URL");
    std::env::remove_var("CAFOFO_DATA_DIR");
    std::env::remove_var("CAFOFO_DB_PATH");
}
