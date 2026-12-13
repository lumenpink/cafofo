use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::service_tokens::ServiceTokenScope;
use std::str::FromStr;
use tracing::info;

/// CLI de token de serviço (#49), no molde do Lauda. Retorna `true` se o
/// comando foi tratado e o servidor não deve subir.
fn run_service_token_cli(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    let Some(command) = args.get(1).map(String::as_str) else {
        return Ok(false);
    };
    if !matches!(
        command,
        "create-service-token" | "list-service-tokens" | "revoke-service-token"
    ) {
        return Ok(false);
    }

    let mut user: Option<String> = None;
    let mut name: Option<String> = None;
    let mut scope = ServiceTokenScope::Read;
    let mut groups: Vec<String> = Vec::new();
    let mut expires_days: Option<u64> = None;
    let mut id: Option<String> = None;

    let mut iter = args[2..].iter();
    while let Some(arg) = iter.next() {
        let mut value = || {
            iter.next()
                .cloned()
                .ok_or_else(|| format!("{arg} exige um valor"))
        };
        match arg.as_str() {
            "--user" => user = Some(value()?),
            "--name" => name = Some(value()?),
            "--scope" => scope = ServiceTokenScope::from_str(&value()?)?,
            "--groups" => {
                groups = value()?
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            }
            "--expires-days" => expires_days = Some(value()?.parse()?),
            "--id" => id = Some(value()?),
            other => return Err(format!("argumento desconhecido: {other}").into()),
        }
    }

    // Identidade de token é decisão de segurança: sem padrão silencioso.
    let user = user.ok_or_else(|| format!("--user é obrigatório para {command}"))?;

    let config = Config::from_env();
    let db = Database::init(&config.db_path)?;

    match command {
        "create-service-token" => {
            let name = name.ok_or("--name é obrigatório para create-service-token")?;
            let created = db.create_service_token(&user, &name, scope, &groups, expires_days)?;
            println!(
                "{}",
                serde_json::json!({
                    "id": created.id,
                    "user_id": user,
                    "name": name,
                    "scope": scope.as_str(),
                    "token": created.token,
                    "expires_at": created.expires_at,
                })
            );
            eprintln!("Guarde o token agora: ele não será exibido de novo.");
        }
        "list-service-tokens" => {
            let tokens = db.list_service_tokens(&user)?;
            println!("{}", serde_json::to_string_pretty(&tokens)?);
        }
        "revoke-service-token" => {
            let id = id.ok_or("--id é obrigatório para revoke-service-token")?;
            let revoked = db.revoke_service_token(&user, &id)?;
            println!(
                "{}",
                serde_json::json!({ "id": id, "user_id": user, "revoked": revoked })
            );
            if !revoked {
                return Err(format!("token {id} não encontrado para {user}").into());
            }
        }
        _ => unreachable!(),
    }

    Ok(true)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // #26: versão canônica de compilação (sincronizada com VERSION
    // pelo CCCP), sem subir servidor nem carregar configuração.
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        println!("mocambo {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if run_service_token_cli(&args)? {
        return Ok(());
    }

    tracing_subscriber::fmt::init();

    let config = Config::from_env();
    info!("Iniciando Mocambo Storage...");
    info!("Storage dir: {:?}", config.storage_dir);
    info!("DB path: {:?}", config.db_path);

    let db = Database::init(&config.db_path)?;
    let app = create_app(config.clone(), db).await?;

    let listener = tokio::net::TcpListener::bind(&config.bind_addr).await?;
    info!("Mocambo rodando em http://{}", listener.local_addr()?);

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
