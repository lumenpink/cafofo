use cafofo::app::create_app;
use cafofo::config::Config;
use cafofo::db::Database;
use cafofo::service_tokens::ServiceTokenScope;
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

/// CLI de configuração XDG (#12): `cafofo config show|get|pin|unpin|
/// set-auto-check|set-channel|set-auto-update`. Retorna `true` se o
/// comando foi tratado e o servidor não deve subir.
fn run_user_config_cli(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    use cafofo::user_config::{config_path, process_env, Channel, UserConfig};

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

/// CLI do updater (#12): `cafofo check-update|update|generate-manifest`.
/// Retorna `true` se o comando foi tratado e o servidor não deve subir.
fn run_updater_cli(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    use cafofo::updater::{
        base_url_from, build_manifest, check_update, install_path, now_unix, rfc3339_now,
        run_update, CheckRequest, UpdateOutcome, UpdateRequest, DEFAULT_BASE_URL,
    };
    use cafofo::user_config::{
        config_path, effective_channel, process_env, state_path, Channel, UserConfig,
    };
    use std::str::FromStr;

    let Some(command) = args.get(1).map(String::as_str) else {
        return Ok(false);
    };
    if !matches!(command, "check-update" | "update" | "generate-manifest") {
        return Ok(false);
    }

    let env = process_env();
    let mut flag_channel: Option<Channel> = None;
    let mut flag_base: Option<String> = None;
    let mut flag_version: Option<String> = None;
    let mut flag_dir: Option<String> = None;
    let mut flag_published_at: Option<String> = None;
    let mut force = false;

    let rest = &args[2..];
    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let value = |i: &mut usize| -> Result<String, Box<dyn std::error::Error>> {
            *i += 1;
            rest.get(*i)
                .cloned()
                .ok_or_else(|| format!("{arg} exige um valor").into())
        };
        match arg {
            "--channel" => flag_channel = Some(Channel::from_str(&value(&mut i)?)?),
            "--base-url" => flag_base = Some(value(&mut i)?),
            "--version" => flag_version = Some(value(&mut i)?),
            "--dir" => flag_dir = Some(value(&mut i)?),
            "--published-at" => flag_published_at = Some(value(&mut i)?),
            "--force" => force = true,
            other => return Err(format!("argumento desconhecido: {other}").into()),
        }
        i += 1;
    }

    if command == "generate-manifest" {
        let channel = flag_channel.ok_or("generate-manifest exige --channel <stable|nightly>")?;
        let version = flag_version.ok_or("generate-manifest exige --version <versão>")?;
        let dir = flag_dir.ok_or("generate-manifest exige --dir <diretório>")?;
        let base = flag_base
            .clone()
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
        let published = flag_published_at.unwrap_or_else(rfc3339_now);
        let manifest = build_manifest(
            channel,
            &version,
            std::path::Path::new(&dir),
            &base,
            &published,
        )?;
        let out = std::path::Path::new(&dir).join(format!("{}.json", channel.as_str()));
        std::fs::write(&out, manifest.to_json())?;
        println!("{}", out.display());
        return Ok(true);
    }

    let config = UserConfig::load(&config_path(&env))?;
    let channel = effective_channel(
        flag_channel,
        env.get("CAFOFO_CHANNEL").map(String::as_str),
        &config,
    );
    let base_url = base_url_from(&env, flag_base.as_deref());
    let current_version = env!("CARGO_PKG_VERSION").to_string();

    match command {
        "check-update" => {
            let check = check_update(&CheckRequest {
                base_url,
                channel,
                force,
                current_version: current_version.clone(),
                config,
                state_path: state_path(&env),
                now_unix: now_unix(),
            })?;
            match (&check.latest_version, check.update_available, check.pinned) {
                (Some(latest), true, _) => {
                    println!(
                        "atualização disponível: {current_version} → {latest} (canal {})",
                        channel.as_str()
                    );
                }
                (Some(latest), false, true) => {
                    println!(
                        "versão {latest} no canal {}, mas o pin bloqueia (atual: {current_version})",
                        channel.as_str()
                    );
                }
                (Some(latest), false, false) => {
                    println!(
                        "sem atualização: atual {current_version}, canal {} tem {latest}",
                        channel.as_str()
                    );
                }
                (None, _, _) => println!("sem atualização (atual: {current_version})"),
            }
        }
        "update" => {
            let outcome = run_update(&UpdateRequest {
                base_url,
                channel,
                force,
                current_version,
                config,
                target: install_path(&env),
            })?;
            match outcome {
                UpdateOutcome::Updated { version, backup } => {
                    println!(
                        "cafofo atualizado para {version} (backup: {})",
                        backup.display()
                    );
                }
                UpdateOutcome::AlreadyCurrent { version } => {
                    println!("cafofo já está atualizado ({version})");
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(true)
}

/// CLI de reconciliação disco → banco (#143): `cafofo reconcile
/// [--dry-run|--apply]`. Sem flag é dry-run — o modo aplicar é
/// explícito. Imprime o relatório em JSON no stdout e não sobe o
/// servidor. O worker de indexação é levantado só pra rodada, pra o
/// registro do órfão passar pelo mesmo caminho dos uploads
/// (registro em `files` + enqueue); encerrado ao fim da varredura.
async fn run_reconcile_cli(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    if args.get(1).map(String::as_str) != Some("reconcile") {
        return Ok(false);
    }
    let mut dry_run = true;
    for arg in &args[2..] {
        match arg.as_str() {
            "--dry-run" => dry_run = true,
            "--apply" => dry_run = false,
            other => return Err(format!("argumento desconhecido: {other}").into()),
        }
    }

    let config = Config::from_env();
    let db = Database::init(&config.db_path)?;

    let (indexer_tx, indexer_rx) = tokio::sync::mpsc::channel(512);
    let indexer_handle = cafofo::indexer::IndexerHandle::new(indexer_tx);
    let vision = cafofo::vision::create_default_embedder();
    let worker =
        cafofo::indexer::start_indexer(indexer_rx, db.clone(), config.storage_dir.clone(), vision);

    let opts = cafofo::reconcile::ReconcileOptions {
        dry_run,
        stability_wait: std::time::Duration::from_millis(config.reconcile_stability_ms),
    };
    let db_scan = db.clone();
    let storage_scan = config.storage_dir.clone();
    let handle_scan = indexer_handle.clone();
    let report = tokio::task::spawn_blocking(move || {
        cafofo::reconcile::reconcile_scan(&db_scan, &storage_scan, Some(&handle_scan), &opts)
    })
    .await?;

    // Fecha a fila e espera o worker drenar a indexação da rodada.
    drop(indexer_handle);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), worker).await;

    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(true)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    // #26: versão canônica de compilação (sincronizada com VERSION
    // pelo CCCP), sem subir servidor nem carregar configuração.
    if matches!(args.get(1).map(String::as_str), Some("--version" | "-V")) {
        println!("cafofo {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if run_user_config_cli(&args)? {
        return Ok(());
    }
    if run_updater_cli(&args)? {
        return Ok(());
    }
    if run_service_token_cli(&args)? {
        return Ok(());
    }
    if run_reconcile_cli(&args).await? {
        return Ok(());
    }

    // #12: checagem de atualização em segundo plano (não-bloqueante,
    // stderr, silêncio se pinado/dentro do intervalo).
    cafofo::updater::startup_check_async();

    tracing_subscriber::fmt::init();

    let config = Config::from_env();
    info!("Iniciando Cafofo Storage...");
    info!("Storage dir: {:?}", config.storage_dir);
    info!("DB path: {:?}", config.db_path);

    let db = Database::init(&config.db_path)?;
    let app = create_app(config.clone(), db).await?;

    let listener = tokio::net::TcpListener::bind(&config.bind_addr).await?;
    info!("Cafofo rodando em http://{}", listener.local_addr()?);

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await?;
    Ok(())
}
