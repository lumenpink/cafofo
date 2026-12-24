# Cliente Rust + Dioxus do Cafofo — desenho (#112)

Desenho permanente da família de clientes do Cafofo na pilha
nova: núcleo de sync em Rust, interface em Dioxus, shim nativo
onde a plataforma exige. Consolida o grill do #112 com a Lumen
(2026-12-21, cinco decisões fechadas, ampliações e correções
registradas nos comentários do ticket). Este documento é o
desenho; nenhuma implementação sai dele direto — a lista de
tickets proposta está no fim, e os tickets só nascem com o sim
da Lumen.

## Mapa atual (conferido em 2026-12-21, por leitura do código)

- **Android**: o único cliente de verdade. App Flutter **100%
  Dart** (sync, fila, WebDAV, hash, rede) **+ shim Kotlin**
  (MainActivity, DocumentsProvider, canais de plataforma), com
  **zero Rust**. APK de **50 MB** — o custo do motor Flutter
  empacotado. Miolo de sync provado de ponta a ponta nos
  #97/#98; contrato em `docs/dev/sync-do-app.md`.
- **Web**: navegação de arquivos (`docs/dev/navegacao-web.md`)
  e, desde o #110, administração de tokens de serviço
  (`docs/dev/tokens-de-servico-web.md`). Não sincroniza nada.
- **Linux**: o FUSE do #61 (`src/drive.rs`, binário
  `cafofo-fuse`) — código mergeado, **nunca montado de
  verdade**; a prova de montagem segue devida. Sem interface
  nem fila visível.
- **Windows**: nem cliente nem FUSE — a unidade mapeada do
  WebClient nativo com token como senha (#63), o mínimo que o
  sistema operacional permite.
- **CLI headless**: superfície da família de clientes (ver
  decisão 3 corrigida e a seção de autenticação): clientes sem
  navegador nem interface, autenticados por token.

Desktop foi coberto por atalhos do sistema operacional, nunca
por um cliente desenhado. E a escolha original do Flutter não
tem registro de decisão deliberada: veio com o nascimento do
projeto, sem grill.

## Decisões fechadas (grill do #112, 2026-12-21)

### 1. Forma: Rust + Dioxus, migração completa

O cliente é Rust com Dioxus — interface renderizada pela
WebView do sistema, sem motor empacotado: a vantagem
multiplataforma do Flutter sem o bloat dele (os 50 MB do APK
atual são a referência do custo). O núcleo de sync é
**reescrito em Rust**; a reescrita é custo assumido de
qualquer caminho Rust e se paga com a regra da prova da
decisão 2. O app Flutter/Dart é o legado a aposentar ao fim
da migração, não a base. **O Kotlin fica**, como camada
nativa fina do Android: DocumentsProvider e os serviços de
fundo do sync são contratos do framework Android,
inexprimíveis em Dart ou Rust. Na forma final, o Android é
Dioxus + núcleo Rust + shim Kotlin.

### 2. Ordem: Android primeiro — e a regra da prova

O núcleo Rust nasce onde o uso é maior: **Android primeiro**;
Windows e Linux desktop vêm depois, sobre o núcleo já
provado. Administração do risco, que é critério permanente
da casa: o cliente Flutter atual **segue sendo o cliente de
produção** até o núcleo Rust passar, no Android, pela prova
de ponta a ponta completa no padrão dos #97/#98 — servidor
real, fila real, hash conferido no servidor, DocumentsProvider
navegando de verdade. O cliente novo nasce ao lado;
**substituição só depois da prova, nunca antes. Sem prova,
sem troca.**

### 3. Modelo: ADR-006 só no desktop; Android como está

- **Desktop**: vale a ADR-006 do ecossistema de arquivos —
  drive montado como face (FUSE no Linux, WinFsp no
  Windows), pastas fixadas escolhidas pela usuária com
  cache integral, resto sob demanda.
- **Android**: o modelo **continua igual está agora** —
  fontes da galeria, fila de envio, sync seletivo,
  DocumentsProvider como entregue. A migração troca a
  pilha, não o modelo.
- **CLI headless** é superfície de primeira classe da
  família, ao lado do app e do desktop.

### 4. Autenticação: login web OIDC na v1; token pra máquina

- Cliente interativo entra pelo **login web completo
  (OIDC via Authelia) já na v1**, com a peça nova no
  servidor que isso exige: hoje o Cafofo só confia nos
  cabeçalhos do proxy (Remote-User) e em tokens de serviço.
- **Mecanismo verificado e escolhido (#114, 2026-12-22):
  fluxo OIDC authorization code + PKCE S256 contra a
  Authelia (RFC 8252).** O cliente abre o navegador do
  sistema, a Authelia autentica e consente, e o código
  volta por redirect pra loopback (`127.0.0.1`) no
  desktop — no Android, o mesmo desenho com app link. A
  credencial de API é o **access token**. **Correção de
  2026-12-24 (decisão da Lumen): o cliente NÃO pede
  `offline_access`** — nada de refresh token como
  credencial durável; o registro do cliente em produção
  saiu com o escopo e um refresh chegou a ser emitido na
  prova do #422, e isso é defeito a corrigir no registro
  (tulipa-infra), não desenho a manter. Access token
  expirado = fluxo de login de novo; a peça do servidor
  (#115) valida o token apresentado, qualquer que seja a
  idade dele, e não muda com esta correção.
  Evidência: a Authelia de produção (configuração
  versionada no tulipa-infra) já é provedora OIDC —
  `identity_providers.oidc` com JWKS e um cliente em
  produção (`homeassistant`, authorization code). Falta
  só registrar o cliente `cafofo` nela: a mudança é do
  tulipa-infra e está proposta no laudo do #114.
- Fatos medidos no protótipo do #114 (Authelia 4.39.28,
  instância local com a mesma forma de configuração,
  9/9 passos verdes): o discovery só aceita PKCE S256;
  o código sai pro redirect de loopback com o `state`
  íntegro; verifier errado toma 400 e o certo, 200 (o
  PKCE vincula o código a quem começou o fluxo); o
  **id_token valida via JWKS** (assinatura, `iss`,
  `aud`, `exp`, `nonce`), mas **não** carrega
  `preferred_username` nem `groups`, e o `sub` é um UUID
  opaco — o id_token prova o login pro próprio cliente e
  não serve de credencial de API; o **access token é
  opaco** (não é JWT), então quem valida é o endpoint
  **userinfo**, que devolve `preferred_username` (o
  `user_id` do Cafofo, conferido pelo `is_valid_username`
  de hoje) e `groups`. Refresh renova sem novo login, e
  o refresh revogado não renova mais.
- Encaixe no servidor (insumo do #115): terceira via no
  `extract_identity` — um Bearer que não é `cafo_svc_`
  vai ao userinfo da Authelia (cache curto amarrado ao
  token, com o trade-off registrado: revogação vale no
  próximo ciclo do cache) e vira `RequestIdentity` com
  `service_token: None` — identidade de **pessoa**, que
  passa no `ensure_not_service_token`. As duas vias de
  hoje (token de serviço e Remote-User) não afrouxam.
- **A peça do #115, como construída (2026-12-24):**
  - Ordem das vias no `extract_identity` (que vira
    `async`): (1) token de serviço apresentado — verifica
    ou 401, como hoje; (2) **Bearer que não é token de
    serviço, com a porta OIDC configurada** — valida no
    userinfo ou 401, **sem cair** pras vias seguintes
    (credencial apresentada e recusada é fail-closed,
    igual à regra do token de serviço); (3) Remote-User
    de proxy confiável, como hoje; (4) `require_auth`/
    default, como hoje. Sem a configuração da porta, um
    Bearer estranho segue ignorado como hoje — a porta
    nasce **desligada** e quem liga é a configuração.
  - Configuração: `CAFOFO_OIDC_USERINFO_URL` (URL
    completa do endpoint userinfo; ausente = porta
    desligada) e `CAFOFO_OIDC_CACHE_TTL_SECS` (padrão
    60). Nenhum registro de cliente nem segredo no
    servidor: quem valida é o userinfo, com o próprio
    token apresentado.
  - Validação (`src/oidc.rs`, `OidcValidator`): GET no
    userinfo com o token, timeout de 5s. 200 com
    `preferred_username` válido pelo `is_valid_username`
    de hoje vira identidade de pessoa (`groups` do
    userinfo, marcador `via_oidc`); qualquer outro
    desfecho — status ≠ 200, rede, timeout, username
    inválido — é **401** (`AuthError::InvalidAccessToken`,
    desafio `Bearer`), nunca 500 e nunca fallback.
  - Cache em memória por hash SHA-256 do token (o token
    em claro não fica guardado), só sucessos, TTL da
    configuração; teto de entradas com varredura dos
    expirados na inserção. O trade-off do cache é o já
    registrado: revogação no provedor vale no próximo
    ciclo.
  - Auditoria: acessos pela porta OIDC são registrados
    na tabela `oidc_access_audit` (usuária, rota, alvo,
    instante) pelos mesmos pontos que hoje auditam token
    de serviço — o `audit_service_token` vira
    `audit_access` e despacha pela origem da identidade.
    Falha de auditoria não derruba a requisição, como
    hoje.
  - Prova do aceite: e2e com servidor real e userinfo
    real — fluxo OIDC completo contra a Authelia de
    produção com a conta `blau` (a conta de provas das
    agentes) gerando o access token, e o servidor local
    operando com ele (listar, subir, baixar); e a suíte
    com userinfo falso cobrindo os fail-closes.
- Recusados nesta verificação: **(b) a troca de código
  emitido na sessão web** — reinventa o authorization
  code uma camada acima, sem discovery, sem JWKS e sem
  bibliotecas padrão; a credencial emitida ou é um token
  de serviço (login de pessoa virando identidade de
  máquina, esbarrando no `ensure_not_service_token` e
  misturando as duas metades do padrão da casa) ou um
  segundo sistema de credenciais sob medida pra desenhar,
  auditar e revogar; e o cliente continuaria precisando
  dirigir o navegador até a web do Cafofo atrás do
  proxy. **O id_token como credencial de API** —
  anti-padrão (a audiência é o cliente, a vida é curta)
  e factualmente insuficiente (sem username nem grupos,
  `sub` opaco não mapeia pro `user_id`). **A introspecção
  como validação do access token** — exigiria um registro
  confidencial separado pro servidor; o userinfo valida
  com o próprio token apresentado. **O device code flow**
  (a Authelia também o expõe) — é pra aparelho sem
  navegador; cliente do Cafofo ou tem navegador, ou é
  headless com token.
- **CLI headless**: sem navegador, a credencial é o **token
  gerado na interface do serviço, com ACL** — o modelo do
  #110 (escopo por token, loja única com a CLI do servidor,
  revogação, auditoria). É a metade de máquina do padrão da
  casa, na seção seguinte.
- O token colado na configuração **não** é o caminho da v1
  dos clientes interativos; o mecanismo de tokens segue
  existindo pros casos de máquina (CLI, drive sem sessão).

### 5. Superfície da v1: paridade com o app Android

O cliente novo nasce completo: **timeline e galeria
incluídas**, fila visível com erros nomeados (a lição do
#97: estado invisível vira fila que some), escolha de
pastas fixadas, configuração e login web. Não é uma máquina
de sync enxuta que ganha cara depois.

## Padrão da casa de autenticação (a forma tulipa de proceder)

A decisão 4 virou padrão da frota, registrado aqui porque o
desenho do Cafofo é a sua primeira instância completa:

- **Login humano: OIDC via Authelia.**
- **Acesso de máquina: tokens gerados na interface do
  próprio serviço, com ACLs** — escopo por token, exibição
  única do valor em claro, revogação com efeito imediato,
  auditoria (o modelo entregue no Cafofo pelo #110).

Lista final (2026-12-21):

- **Lauda** — no padrão (o SSO OIDC já pedido no lauda#219).
- **Cafofo** — este desenho.
- **Trama** — desenho próprio pela **dupla auth**: o
  IndieAuth, deliberado da web independente, convive com o
  padrão da casa; não é exceção esquecida.
- **Mandu** — no padrão.
- **Orô** — o servidor XMPP futuro, já nasce no padrão. A
  **Prosa** é o cliente **web** que compartilha o login do
  Lauda.
- **Fuxico** — entra no padrão, aplicado ao **fuxico-rs**.
- **Quati** — **fora por desenho**: não pode usar Authelia
  (contexto offline de sala de aula); usa base própria de
  usuárias. Registrado como decisão, não como pendência.
- A **Gambi** (Forgejo) tem sistema de identidades próprio
  e fica como par da Authelia, não como cliente dela.

## Alternativas recusadas (com o porquê)

- **Flutter desktop** (o app atual ganhando alvo desktop):
  mantém a ilha Dart na frota — todo o resto é Rust, PHP,
  JavaScript e Shell — e o peso do motor em toda plataforma.
- **Híbrido Flutter + drive Rust**: duas manutenções e uma
  costura FFI que hoje não existe, sem ganho sobre a
  migração completa.
- **Ordem Linux → Windows → Android** (a recomendada pela
  Blau, pelo risco): a Lumen decidiu o contrário com o
  risco nomeado — a reescrita nasce na plataforma de maior
  uso, com a perna mobile do Dioxus sendo a menos madura e
  o aceite Android sendo o mais caro. O risco se administra
  pela regra da prova da decisão 2, não pela ordem.
- **Espelho local completo** (pasta sincronizada de tudo):
  jogaria fora o desenho de economia de espaço da ADR-006
  que sustenta o uso no tablet.
- **Token colado como caminho da v1**: era o padrão do app
  atual; a v1 nasce com login web de verdade, e o token
  fica no seu lugar de máquina.
- **Pareamento pelo navegador como atalho** (código curto
  agora, login completo depois): recusado — o login
  completo entra já, não como refinamento posterior.
- **Superfície mínima sem timeline** (núcleo + status +
  fila, a recomendada pela Blau pelo custo): a Lumen
  assumiu o custo da paridade na v1 com ele nomeado.
- **Cliente sem janela** (só núcleo e bandeja, resto na
  web): a fila longe de onde o erro acontece repete a
  invisibilidade do #97 noutra forma.
- **Android intocado pra sempre** (migração só do desktop):
  recusada como forma final — o alvo é a frota inteira numa
  pilha só.

## Arquitetura proposta

- **Núcleo de sync em Rust, como crate no próprio repo do
  Cafofo** (membro de workspace novo, ao lado da crate do
  servidor). Domínio puro com portas, sem I/O direto
  (GOST-27): varredura de fontes, fila persistente que
  nunca rebaixa estado, hash em fluxo, cliente WebDAV +
  `/api/sync` (manifesto, pin, tombstones), regras de
  conflito do #60 e de remoção do #65/#67, erros nomeados
  por item, timeouts — o contrato de `docs/dev/sync-do-app.md`
  reexpresso em Rust. **Por que no mesmo repo**: o contrato
  que o núcleo consome (WebDAV + `/api/sync`) é versionado
  junto com o servidor, os documentos irmãos moram aqui, e
  o `src/drive.rs` do servidor é a referência de semântica
  do drive. Repo próprio só quando aparecer um **segundo
  consumidor** do núcleo — aí ele se extrai, como o Tekó
  saiu do Trama; antes disso, repo separado é custo sem
  cliente.
- **Interface Dioxus por plataforma** sobre o núcleo,
  renderizando na WebView do sistema (WebKitGTK no Linux,
  WebView2 no Windows, WebView do Android): um código de
  interface, nenhum motor empacotado.
- **Shim Kotlin no Android**: DocumentsProvider e serviços
  de fundo, falando com o núcleo Rust — a única camada
  nativa, fina por desenho.
- **Drive desktop sob a ADR-006**: FUSE no Linux (linhagem
  do `src/drive.rs`) e WinFsp no Windows, ambos sobre o
  núcleo. O caminho do #63 (WebClient mapeado) **aposenta**
  quando o cliente Windows pousar.
- **CLI headless** sobre o mesmo núcleo, autenticada por
  token de interface com ACL — nenhuma lógica de sync
  própria.
- **Servidor**: ganha só a peça de autenticação da decisão
  4. O resto do contrato (WebDAV, `/api/sync`, tokens) já
  existe e não muda por este desenho.


## Tickets de implementação PROPOSTOS (não criados)

Em ordem. A criação é passo seguinte, com o sim da Lumen;
cada aceite é esboço, a refinar na criação do ticket.

1. **Verificação do mecanismo de login OIDC do cliente.**
   Conferir na Authelia real e no código qual mecanismo
   sustenta o login web do cliente: fluxo OIDC com validação
   no servidor × troca de código da sessão web. *Aceite*:
   mecanismo escolhido com evidência (protótipo mínimo de
   ponta a ponta contra a Authelia de verdade), recusados
   registrados, e a escolha escrita de volta neste documento.
   **Feito no #114**: escolhido o authorization code + PKCE
   com validação no servidor via userinfo — ver a seção 4.
2. **Servidor: peça de autenticação do cliente.** A rota e o
   fluxo que emitem e validam a credencial do cliente a
   partir do login web, com auditoria, convivendo com
   Remote-User e tokens de serviço sem afrouxar nenhum dos
   dois. *Aceite*: e2e contra servidor real — login web
   resulta em cliente autenticado e operando; identidade de
   token segue recusada onde já é; suíte verde.
3. **Núcleo de sync em Rust** (a crate da seção de
   arquitetura): varredura, fila persistente, hash em
   fluxo, cliente WebDAV + `/api/sync`, erros nomeados.
   *Aceite*: suíte de contrato verde + e2e contra servidor
   real semeado reproduzindo os cenários do #97 (MKCOL antes
   do PUT, falha nomeada por item, fila que nunca rebaixa
   estado) com itens conferidos no servidor por listagem e
   hash.
4. **Prova do núcleo no Android** (harness no padrão do
   #98, rodando no obizero via tulipa-infra): o núcleo sob
   o shim Kotlin, nos cenários de fila e de
   DocumentsProvider. *Aceite*: prova verde nos cenários —
   navegação real no Files, servidor fora respondendo sem
   travar com a falha nomeada, servidor lento sem bloquear
   as consultas. É este verde que destrava a troca da
   decisão 2.
5. **App Android Dioxus em paridade**: timeline, galeria,
   fila, fixadas, configuração e login web sobre o núcleo +
   shim Kotlin. *Aceite*: e2e no padrão dos #97/#98 +
   aceite no aparelho da Lumen; o Flutter só aposenta
   depois deste verde (ticket 9).
6. **CLI headless** sobre o núcleo, autenticada por token
   de interface com ACL. *Aceite*: sync completo por CLI
   com token `rw` conferido no servidor; token revogado
   recebe 401; nenhum passo pede navegador.
7. **Desktop Linux**: Dioxus + drive FUSE sob a ADR-006.
   *Aceite*: **monta de verdade** (a prova que o #61 deve),
   pasta fixada com cache integral conferido em disco,
   arquivo fora da fixada lido sob demanda, fila e estado
   visíveis na interface.
8. **Desktop Windows**: Dioxus + WinFsp sob a ADR-006;
   aposenta o caminho do #63. *Aceite*: drive funcionando
   no Windows da Lisi com login web, e os scripts do
   WebClient removidos do repo com o #63 fechado.
9. **Aposentadoria do Flutter**: remover o app Dart e os
   alvos mortos quando o Android novo for o cliente de
   produção. *Aceite*: repo sem `mobile/` em Dart, CI sem
   Flutter, e o contrato de sync do app antigo arquivado
   como histórico apontando pra este desenho.

## Árvore de decisão pra Natasha

- Flutter sem grill na origem → peso medido (APK de 50 MB)
  e ilha Dart na frota → **Rust + Dioxus, migração
  completa** (decisão 1). *Reabre se*: o Dioxus mobile se
  provar inviável na prova do ticket 4 — aí a ordem e a
  forma do Android voltam ao grill, com a evidência na
  mesa, e o desktop segue em Rust sem esperar.
- Uso maior no Android → **núcleo nasce no Android**
  (decisão 2), com o risco administrado pela regra: Flutter
  é produção até a prova completa do núcleo. *Reabre se*:
  a prova do ticket 4 falhar por limite da pilha, não do
  núcleo — o desenho manda separar as duas falhas antes de
  qualquer troca de ordem.
- ADR-006 já decidia o desktop → **drive + fixadas +
  sob demanda só no desktop**; Android mantém o modelo que
  funciona (decisão 3). *Reabre se*: a prova de montagem
  do ticket 7 mostrar que o FUSE não sustenta o modelo —
  o desenho do drive volta, o do núcleo não.
- Authelia já é a porta humana da casa e o #110 entregou
  token com ACL → **OIDC pras pessoas, token pras
  máquinas**, e o par vira padrão da frota (decisão 4).
  *Reabre se*: a verificação do ticket 1 provar que a
  Authelia não sustenta nenhum dos dois mecanismos — aí o
  mecanismo volta ao grill, o padrão (OIDC + token) não.
- Paridade de superfície (decisão 5) é custo assumido com
  nome: a v1 não nasce enxuta. *Reabre se*: a paridade
  atrasar a prova do núcleo — a regra da prova manda no
  cronograma, e a superfície fatiaria por ticket, nunca o
  contrário.
