//! Drive Windows (#63): o WebClient do Windows só fala Basic —
//! token de serviço como senha — e exige OPTIONS/PROPFIND/LOCK/
//! Range/MOVE de verdade. Teste contra o servidor real; a máquina
//! da Lisi é o passo que fecha o ticket.

use mocambo::app::create_app;
use mocambo::config::Config;
use mocambo::db::Database;
use mocambo::service_tokens::ServiceTokenScope;
use tempfile::tempdir;
use tokio::net::TcpListener;

async fn spawn() -> (String, Database, tempfile::TempDir) {
    let temp = tempdir().unwrap();
    let mut config = Config::new_for_test(temp.path());
    config.require_auth = true;
    let db = Database::init(&config.db_path).unwrap();
    let app = create_app(config, db.clone()).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{}", addr), db, temp)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test]
async fn basic_com_token_de_servico_autentica_com_escopo() {
    let (base, db, _temp) = spawn().await;
    let rw = db
        .create_service_token("lisi", "windows-lisi", ServiceTokenScope::Rw, &[], None)
        .unwrap();
    let read = db
        .create_service_token(
            "lisi",
            "windows-leitura",
            ServiceTokenScope::Read,
            &[],
            None,
        )
        .unwrap();
    let http = client();

    // Sem autenticação: 401 pedindo Basic (é o que faz o Windows
    // pedir e guardar a credencial da unidade mapeada).
    let res = http
        .get(format!("{}/dav/Drive/", base))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);
    let challenge = res
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        challenge.contains("Basic"),
        "401 deve desafiar Basic: {challenge}"
    );

    // Basic usuária:token-rw escreve e lê no WebDAV e na API.
    let res = http
        .put(format!("{}/dav/Drive/ola.txt", base))
        .basic_auth("lisi", Some(&rw.token))
        .body("ola do windows")
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "PUT basic rw: {}", res.status());
    let res = http
        .get(format!("{}/dav/Drive/ola.txt", base))
        .basic_auth("lisi", Some(&rw.token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.text().await.unwrap(), "ola do windows");
    let res = http
        .get(format!("{}/api/sync/manifest?device_id=windows-lisi", base))
        .basic_auth("lisi", Some(&rw.token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    // Token read não escreve, nem via Basic.
    let res = http
        .put(format!("{}/dav/Drive/nao-pode.txt", base))
        .basic_auth("lisi", Some(&read.token))
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::FORBIDDEN);

    // Usuária diferente da dona do token: fechado, sem fallback.
    let res = http
        .get(format!("{}/dav/Drive/ola.txt", base))
        .basic_auth("outra", Some(&rw.token))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Token com prefixo mas inválido: fechado.
    let res = http
        .get(format!("{}/dav/Drive/ola.txt", base))
        .basic_auth("lisi", Some("moca_svc_invalido"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Basic comum (senha sem prefixo de token) não vira identidade:
    // continua 401 com require_auth, como antes desta fatia.
    let res = http
        .get(format!("{}/dav/Drive/ola.txt", base))
        .basic_auth("lisi", Some("senha-comum"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn webclient_options_propfind_lock_range_move() {
    let (base, db, _temp) = spawn().await;
    let rw = db
        .create_service_token("lisi", "windows-lisi", ServiceTokenScope::Rw, &[], None)
        .unwrap();
    let http = client();
    let auth = |req: reqwest::RequestBuilder| req.basic_auth("lisi", Some(&rw.token));

    let res = auth(http.put(format!("{}/dav/Drive/documento.txt", base)))
        .body("conteudo para o windows mapear")
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "PUT: {}", res.status());

    // OPTIONS anuncia DAV (o WebClient decide o que pode fazer).
    let res = auth(http.request(reqwest::Method::OPTIONS, format!("{}/dav/Drive/", base)))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "OPTIONS: {}", res.status());
    let dav = res
        .headers()
        .get("dav")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        dav.contains('1'),
        "cabeçalho DAV deve anunciar classe 1: {dav}"
    );

    // PROPFIND Depth: 1 lista com as propriedades que o Explorer lê.
    let res = auth(http.request(
        reqwest::Method::from_bytes(b"PROPFIND").unwrap(),
        format!("{}/dav/Drive/", base),
    ))
    .header("Depth", "1")
    .header("Content-Type", "application/xml")
    .body(
        "<?xml version=\"1.0\"?><propfind xmlns=\"DAV:\"><prop>\
         <displayname/><getcontentlength/><resourcetype/><getlastmodified/>\
         </prop></propfind>",
    )
    .send()
    .await
    .unwrap();
    assert_eq!(res.status().as_u16(), 207, "PROPFIND deve ser 207");
    let body = res.text().await.unwrap();
    // displayname não é sintetizado pelo dav-server; o Explorer
    // deriva o nome do href (comportamento comum em WebDAV).
    for expected in [
        "/dav/Drive/documento.txt",
        "getcontentlength",
        "resourcetype",
        "getlastmodified",
    ] {
        assert!(body.contains(expected), "PROPFIND sem {expected}: {body}");
    }

    // LOCK/UNLOCK (Office e Explorer pedem; sem lock, abre só leitura).
    let res = auth(http.request(
        reqwest::Method::from_bytes(b"LOCK").unwrap(),
        format!("{}/dav/Drive/documento.txt", base),
    ))
    .header("Content-Type", "application/xml")
    .body(
        "<?xml version=\"1.0\"?><lockinfo xmlns=\"DAV:\">\
         <lockscope><exclusive/></lockscope><locktype><write/></locktype>\
         </lockinfo>",
    )
    .send()
    .await
    .unwrap();
    assert!(res.status().is_success(), "LOCK: {}", res.status());
    let lock_body = res.text().await.unwrap();
    assert!(
        lock_body.contains("locktoken"),
        "LOCK deve devolver locktoken: {lock_body}"
    );
    let token_start = lock_body.find("urn:uuid:").unwrap_or(0);
    let token: String = lock_body[token_start..]
        .chars()
        .take_while(|c| *c != '<' && *c != '>')
        .collect();
    let res = auth(http.request(
        reqwest::Method::from_bytes(b"UNLOCK").unwrap(),
        format!("{}/dav/Drive/documento.txt", base),
    ))
    .header("Lock-Token", format!("<{}>", token.trim()))
    .send()
    .await
    .unwrap();
    assert!(
        res.status().is_success(),
        "UNLOCK: {} token={token:?} lock_body={lock_body}",
        res.status()
    );

    // Range: leitura parcial sob demanda.
    let res = auth(http.get(format!("{}/dav/Drive/documento.txt", base)))
        .header("Range", "bytes=0-7")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(res.text().await.unwrap(), "conteudo");

    // MOVE dentro da unidade mapeada.
    let res = auth(http.request(
        reqwest::Method::from_bytes(b"MOVE").unwrap(),
        format!("{}/dav/Drive/documento.txt", base),
    ))
    .header("Destination", format!("{}/dav/Drive/renomeado.txt", base))
    .send()
    .await
    .unwrap();
    assert!(res.status().is_success(), "MOVE: {}", res.status());
    let res = auth(http.get(format!("{}/dav/Drive/renomeado.txt", base)))
        .send()
        .await
        .unwrap();
    assert_eq!(res.text().await.unwrap(), "conteudo para o windows mapear");
}
