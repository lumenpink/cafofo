# Spec: drive no Windows para a Lisi — WebDAV mapeado agora, WinFsp se a semântica faltar

- Ticket: [lumen/mocambo#63](https://gambi.2lp.in/lumen/mocambo/issues/63)
- Origem: ADR-006 decisão 5 ("também no Windows, sem esquecer a
  Lisi"); mesma regra de pasta fixada e de conflito dos outros
  clientes (#59/#60).
- Status: suporte de servidor + scripts implementados; **teste na
  máquina da Lisi pendente** — o ticket fica aberto até esse teste
  decidir se WebDAV basta ou se WinFsp entra.
- Data: 2026-12-13

## Contexto (Natasha)

A Lisi usa Windows. Drive montado lá tem dois caminhos clássicos:

| | WebDAV mapeado (WebClient do Windows) | WinFsp |
|---|---|---|
| Instalação | nenhuma: o Windows já mapeia unidade WebDAV | driver + programa cliente nosso |
| Semântica | limitada: cache do redirector, lock fraco, limite padrão de 50 MB por arquivo (registro `FileSizeLimitInBytes`), lento em pasta com muito arquivo | drive de verdade, semântica nossa (mesmo núcleo do FUSE Linux) |
| Pasta fixada integral | não nativo: precisa do script de sincronização ao lado | nativo no cliente |
| Obra e manutenção | suporte no servidor + scripts | cliente Windows inteiro para manter |
| Autenticação | só Basic/Digest/NTLM — **não manda Bearer** | a nossa (token Bearer) |

Decisão desta fatia: **WebDAV mapeado + script de cache integral
das pastas fixadas**, porque entrega drive hoje sem driver, e o
gargalo real era autenticação (abaixo). WinFsp continua sendo o
caminho se o teste na máquina dela mostrar semântica insuficiente
(lock de Office, arquivo grande, lentidão) — aí o núcleo
`src/drive.rs` do #61 é reaproveitado com uma casca WinFsp, sem
reescrever regra nenhuma. Decidir sem o teste real seria fingir.

## O gargalo que faltava no servidor

O servidor só aceitava token de serviço em `Authorization: Bearer`
(#49/#51) ou `Remote-User` de proxy confiável. O WebClient do
Windows não manda Bearer: sem Basic, a unidade mapeada nem
autentica. Suporte implementado:

- **Basic com token de serviço como senha**: `Authorization: Basic
  base64(<usuária>:<token rw>)`. Só é tratado como token quando a
  senha tem o prefixo `moca_svc_`; Basic comum continua ignorado
  como antes (Authelia na frente não quebra). Token apresentado
  mas inválido/expirado, ou usuária diferente da dona do token:
  `401` fechado, sem cair para fallback.
- **`401` com `WWW-Authenticate: Basic realm="Mocambo"`**: é o que
  faz o Windows pedir e guardar a credencial da unidade mapeada
  (e clientes WebDAV genéricos se comportarem).
- Escopo continua o do token: `read` não escreve, `rw` escreve;
  auditoria igual à do Bearer. Só usar sobre HTTPS (a senha é o
  token): a borda pública já é HTTPS via Caddy.

## Contrato entregue

### Servidor (testado aqui)

- Basic-token autentica API e WebDAV; token errado, usuária
  trocada e token `read` escrevendo são recusados.
- Comportamento que o WebClient exige, contra o servidor real:
  `OPTIONS` com cabeçalho `DAV`, `PROPFIND Depth: 1` com
  `getcontentlength`/`resourcetype`/`getlastmodified` (nome vem
  do `href`; `displayname` não é sintetizado pelo dav-server), `LOCK`/
  `UNLOCK`, `PUT`/`GET`, `GET` com `Range` (leitura parcial sob
  demanda) e `MOVE`.

### Cliente Windows (`windows/`)

- `README.md`: passo a passo para a Lisi (criar token, mapear,
  limites conhecidos, como reportar o que faltar).
- `mapear-mocambo.ps1`: mapeia a unidade (padrão `M:`) para
  `https://<servidor>/dav` com persistência, pedindo o token sem
  ecoar e sem gravar em arquivo.
- `sincronizar-fixadas.ps1`: cache integral das pastas fixadas do
  dispositivo `windows-lisi` numa pasta local — lê o manifesto,
  baixa o que falta/divergiu (SHA-256), sobe edição local pela
  adjudicação do #60 com `base_sha256` guardado em arquivo de
  estado, aplica tombstone (#67) apagando a cópia local. O resto
  continua sob demanda pela unidade mapeada.
- `registrar-tarefa.ps1`: tarefa agendada (logon + a cada 30 min)
  rodando a sincronização das fixadas.

## Fora desta fatia (declarado)

- **Teste na máquina da Lisi** (o passo que fecha o ticket):
  mapear, abrir/salvar arquivo grande e pequeno, Office com lock,
  offline com pasta fixada, reiniciar e a unidade voltar. Scripts
  PowerShell escritos sem máquina Windows aqui: sintaxe não
  executada, só revisada.
- Cliente WinFsp: só se o teste mostrar necessidade.
- Elevar o limite de 50 MB do WebClient é registro na máquina
  dela; o README explica, o script não mexe em registro sem ela
  pedir.

## Critérios de aceite (DD-TDD)

- Testes Rust do Basic-token (válido, inválido, usuária trocada,
  escopo) e do comportamento WebDAV para o WebClient.
- `cargo test`, `fmt --check`, `clippy -D warnings` limpos.
- Ticket **aberto** com o passo da Lisi nomeado até o teste real.
