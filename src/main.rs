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

/// CLI de configuração XDG (#12): `mocambo config show|get|pin|unpin|
/// set-auto-check|set-channel|set-auto-update`. Retorna `true` se o
/// comando foi tratado e o servidor não deve subir.
fn run_user_config_cli(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    use mocambo::user_config::{config_path, process_env, Channel, UserConfig};

    if args.get(1).map(String::as_str) != Some("config") {
        return Ok(false);
    }
    let path = config_path(&process_env());
    let mut config = UserConfig::load(&path)?;
    let sub = args.get(2).map(String::as_str).unwrap_or("show");
    let value = args.get(3).map(String::as_str);

    let parse_bool = |raw: Option<&str>, name: &str| -> Result<bool, Box<dyn std::error::Error>> {
        match raw {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(format!("{name} exige <true|false>").into()),
        }
    };

    match sub {
        "show" => {
            println!("# {}", path.display());
            print!("{}", toml::to_string_pretty(&config)?);
        }
        "get" => match value {
            None => print!("{}", toml::to_string_pretty(&config)?),
            Some("channel") => println!("{}", config.channel.as_str()),
            Some("pinned") => println!("{}", config.pinned),
            Some("pin") => println!("{}", config.pin.as_deref().unwrap_or("")),
            Some("auto_check") => println!("{}", config.auto_check),
            Some("check_interval_hours") => println!("{}", config.check_interval_hours),
            Some("auto_update") => println!("{}", config.auto_update),
            Some(other) => return Err(format!("chave desconhecida: {other}").into()),
        },
        "pin" => {
            config.pinned = true;
            config.pin = Some(
                value
                    .map(str::to_string)
                    .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
            );
            config.save(&path)?;
            println!("pin = \"{}\"", config.pin.as_deref().unwrap_or(""));
        }
        "unpin" => {
            config.pinned = false;
            config.pin = None;
            config.save(&path)?;
            println!("pinned = false");
        }
        "set-auto-check" => {
            config.auto_check = parse_bool(value, "set-auto-check")?;
            config.save(&path)?;
            println!("auto_check = {}", config.auto_check);
        }
        "set-auto-update" => {
            config.auto_update = parse_bool(value, "set-auto-update")?;
            config.save(&path)?;
            println!("auto_update = {}", config.auto_update);
        }
        "set-channel" => {
            let raw = value.ok_or("set-channel exige <stable|nightly>")?;
            config.channel = Channel::from_str(raw)?;
            config.save(&path)?;
            println!("channel = \"{}\"", config.channel.as_str());
        }
        other => {
            return Err(format!(
                "subcomando desconhecido: config {other} \
                 (show|get|pin|unpin|set-auto-check|set-channel|set-auto-update)"
            )
            .into())
        }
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
    if run_user_config_cli(&args)? {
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
