# Tokens de serviço — crate `cara-cracha` (#125; base #49/#110)

Contrato permanente dos tokens de serviço do Mocambo
(`moca_svc_...`, nascidos no #49, com administração web do #110).
Desde o #125 a implementação é a crate compartilhada
**`cara-cracha`** (módulo `tokens`), da Forma Tulipa de Autenticar:
o Mocambo é o adotante de referência da crate. Este documento é o
contrato do serviço; o contrato comum dos adotantes é o
`docs/contrato.md` do repositório `lumen/cara-cracha` (§3).

## Arquitetura

- Dependência: `cara-cracha = "=0.1.0-dev.1"` do registro da
  Gambi (pin exato, como os demais consumidores da casa). Entram
  o núcleo puro (`ServicoTokens`), o adaptador SQLite
  (`LojaSqlite`) e o adaptador axum (rotas do contrato + página).
- O Mocambo declara o próprio **catálogo** e a **configuração**
  (`src/tokens.rs`): serviço `mocambo`, prefixo `moca_svc_`.
- As rotas da crate são mergeadas na raiz do roteador do Mocambo:
  `GET /tokens` (página da crate), `GET|POST /api/service-tokens`,
  `DELETE /api/service-tokens/{id}` e
  `GET /api/service-tokens/catalog`. A página `/tokens` é a
  montagem da crate — nenhum HTML de tokens é mantido neste repo.
- A **verificação de uso** (Bearer ou senha Basic, molde do #49)
  também passa pelo núcleo da crate (`verificar`), chamada pela
  extração de identidade (`src/auth.rs`) através da `Database`.
  O resultado é traduzido para o `VerifiedServiceToken` interno:
  escopo efetivo `rw` se a lista de escopos contém `rw`, senão
  `read`; grupos são as restrições do tipo `grupo`.
- A **CLI de emergência** (`create-service-token`,
  `list-service-tokens`, `revoke-service-token`) continua no
  binário, sobre a MESMA loja da crate, via `Database` — os
  `--groups` da CLI viram restrições do tipo `grupo` na criação.

## Catálogo de escopos do Mocambo

Publicado em `GET /api/service-tokens/catalog` e conferido contra
os escopos reais da validação (`src/auth.rs`/`src/db`):

| id     | rótulo            | risco   | restrições aceitas |
|--------|-------------------|---------|--------------------|
| `read` | Leitura           | leitura | `grupo`            |
| `rw`   | Leitura e escrita | escrita | `grupo`            |

Decisão registrada: os ids são os escopos reais herdados do #49
(`read`/`rw`), não os ids ilustrativos do exemplo do contrato da
crate — renomear quebraria os tokens já emitidos e a checagem de
escopo da autenticação, sem ganho. O teto de validade segue a
regra comum: 365 dias para `leitura`/`escrita` (a API recusa
acima do teto; a CLI idem, via núcleo).

## Armazenamento e migração

- A loja da crate vive no **mesmo arquivo** do banco do Mocambo
  (o caminho é a configuração do app, `MOCAMBO_DB_PATH`), nas
  tabelas próprias da crate (`cara_cracha_tokens`,
  `cara_cracha_token_escopos`, `cara_cracha_token_restricoes`,
  `cara_cracha_token_auditoria`), aplicadas pela `LojaSqlite` na
  abertura.
- **Migração zero, não destrutiva**: na abertura do banco
  (`Database::init`), as linhas da tabela legada `service_tokens`
  são carregadas para a loja da crate pela porta `LojaTokens`
  (id, dona, nome, hash, criação, expiração, revogação; o escopo
  vira a lista de escopos; os `groups` viram restrições do tipo
  `grupo`; a auditoria legada do token é copiada junto). A
  operação é idempotente: token já presente na loja é pulado.
  As tabelas legadas (`service_tokens`, `service_token_audit`)
  ficam intactas no arquivo, mas nada mais lê ou escreve nelas —
  a loja única passa a ser a da crate. Token criado antes da
  troca segue válido, com o mesmo valor, escopo e grupos.
- Só o hash SHA-256 persiste; o valor em claro só existe na
  resposta da criação (regra comum 1/2).

## Identidade e guardas nas rotas de gestão

- A sessão é a da Authelia (`Remote-User`/`Remote-Groups`), como
  no adaptador da crate. Guarda herdada do #110 e mantida na
  adoção: cabeçalho `Remote-*` só é aceito vindo de proxy
  confiável (`trusted_proxy_cidrs`, a mesma regra do
  `extract_identity`) — um middleware sobre as rotas da crate
  devolve `403` quando o cabeçalho chega de origem não confiável.
- Token de serviço apresentado às rotas de gestão: válido →
  `403` (token não gerencia token); inválido/expirado/revogado →
  `401` sem fallback (regras comuns 5 e 8), decidido pelo núcleo.
- Gestão em nome de identidade de serviço (regra comum 9): o
  Mocambo **não declara identidades de serviço gerenciáveis**
  nesta adoção (`ConfigGestao` com lista vazia) — cada usuária
  administra só os próprios tokens, como no #110.

## Formas da API (contrato §3.1 da crate)

- Criar: `POST /api/service-tokens` com `nome`, `escopos`
  (lista de ids do catálogo) e `validade_dias` (obrigatória,
  dentro do teto). Resposta `201` com os metadados e o campo
  `token` em claro, uma única vez.
- Listar: `GET /api/service-tokens` — só metadados (`id`,
  `dona`, `nome`, `identificacao`, `escopos`, `restricoes`,
  `criado_em`, `expira_em`, `ultimo_uso`, `revogado`).
- Revogar: `DELETE /api/service-tokens/{id}` — efeito imediato;
  o uso seguinte do token é `401`. Id de outra usuária é `404`.
- Catálogo: `GET /api/service-tokens/catalog` — o JSON do
  catálogo acima, para o painel de gestão renderizar a criação
  sem conhecer a ACL interna.

Nota de compatibilidade: as formas JSON são as do contrato comum
da crate (que sucede as formas locais do #110: `name`/`scope`/
`expires_days`); rotas, semântica e a loja única são as mesmas.

## Prova de aceite

`scripts/e2e-tokens-web-local.sh`, contra o servidor real com
`MOCAMBO_REQUIRE_AUTH=1` e a sessão simulada como em produção
(`Remote-User` a partir do loopback confiável):

1. semeia um token **legado** direto na tabela `service_tokens`
   (hash de um valor conhecido, escopo `rw`, com grupo) antes de
   subir — depois do boot ele autentica (migração zero) e o grupo
   vale na ACL;
2. cria um token `rw` pela API da crate e captura o valor
   exibido uma vez;
3. usa o token novo como senha Basic num PUT WebDAV e confere o
   arquivo por listagem e sha256;
4. a listagem da API mostra o token novo, o legado migrado e o
   criado pela CLI; o `list-service-tokens` da CLI mostra o da
   web (loja única nos dois sentidos);
5. `GET /api/service-tokens/catalog` responde o catálogo e os
   ids conferem com os escopos aceitos na criação;
6. revoga o token novo pela API: o uso seguinte é `401`;
   revoga o da CLI pela CLI: idem;
7. as rotas de gestão autenticadas COM token de serviço são
   recusadas (`403` com token válido);
8. `GET /tokens` serve a página da crate e nenhuma listagem
   expõe token em claro.

Os testes Rust de `tests/service_tokens_web_test.rs` cobrem o
contrato das rotas na nova forma, e `tests/service_token_test.rs`
o comportamento da loja via `Database` (criar/verificar/revogar,
migração do legado e teto de validade).
