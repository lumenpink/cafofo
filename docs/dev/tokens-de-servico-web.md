# Administração web de tokens de serviço (#110)

Contrato permanente da interface web de administração de tokens
de serviço (`moca_svc_...`, nascidos no #49), servida pelo próprio
servidor Mocambo. Vale para a página em `/tokens` e para as rotas
`GET|POST /api/service-tokens` e `DELETE /api/service-tokens/{id}`.

## Estado de fato (conferido em 2026-12-21, por leitura do código)

- Token de serviço só nascia pela **CLI no host**
  (`create-service-token`, `list-service-tokens`,
  `revoke-service-token` em `src/main.rs`). O roteador não tinha
  nenhuma rota de administração de tokens.
- A loja já é única no banco: `create_service_token`,
  `list_service_tokens` e `revoke_service_token` em `src/db`
  operam a tabela `service_tokens`, onde fica **só o hash
  SHA-256** do token; o valor em claro só existe na criação.
- A guarda `ensure_not_service_token` (`src/auth.rs`) já existe:
  identidade vinda de token de serviço recebe `403` — token não
  cunha token.
- Sem essa tela, emitir a credencial que clientes WebDAV sem
  sessão web da Authelia exigem (o caso do #63, Windows da Lisi:
  WebClient só faz Basic, e a credencial aceita é o token como
  senha) exigia console no host. Este ticket remove o console
  do caminho.

## Contrato

- **Loja única, sem caminho paralelo**: a web usa as MESMAS
  funções do banco da CLI. Token criado na web aparece no
  `list-service-tokens` da CLI e vice-versa.
- **Página** em `/tokens`, no espírito da tela de conflitos
  (#60): lista os tokens da usuária, cria e revoga. A página
  principal ganha um link "Tokens" ao lado do de "Conflitos".
- **Identidade**: as rotas de administração extraem a identidade
  como as demais (`extract_identity`: token apresentado tem
  precedência e precisa verificar; senão vale o `Remote-User`
  do proxy confiável/Authelia) e aplicam
  `ensure_not_service_token` — identidade de token de serviço é
  **recusada com 403** em listar, criar e revogar.
- **Escopo por usuária**: listar, criar e revogar operam sempre
  com o `user_id` da identidade da sessão. Não há parâmetro que
  peça os tokens de outra usuária; revogar id de outra é como
  revogar id inexistente (`404`).
- **Criar** (`POST /api/service-tokens`): corpo JSON com `name`
  (obrigatório, não vazio), `scope` (`read` ou `rw`; ausente =
  `read`, como o padrão da CLI) e `expires_days` (opcional;
  ausente = 365 dias, o padrão do modelo). Os grupos do token
  web nascem vazios, como no padrão da CLI sem `--groups`.
  A resposta (`201`) traz os metadados e o campo `token` com o
  valor em claro **uma única vez**; a página o exibe num bloco
  de aviso ("guarde agora: não será exibido de novo") e não o
  persiste em lugar nenhum — nem storage do navegador, nem a
  listagem, que só tem metadados.
- **Listar** (`GET /api/service-tokens`): só metadados (`id`,
  `name`, `scope`, `groups`, `created_at`, `expires_at`,
  `revoked`) — nunca token, nunca hash.
- **Revogar** (`DELETE /api/service-tokens/{id}`): marca
  `revoked`; o uso seguinte do token é `401` (a verificação do
  #49 já recusa revogado). Revogar id inexistente ou de outra
  usuária devolve `404`.
- **Auditoria**: criar e revogar pela web são registrados na
  MESMA `service_token_audit` dos acessos, via
  `audit_service_token_access` com o id do token afetado e a
  rota de administração como `route` — quem cunhou ou revogou
  fica rastreável pelo mesmo trilho.
- **Fora do contrato**: criar conta na Authelia/LLDAP ou gerenciar
  usuárias (a Authelia é a dona das contas); mudar o modelo do
  token (formato, hash, escopos, validade padrão) ou a CLI;
  links públicos de compartilhamento (`shares`).

## Prova de aceite

`scripts/e2e-tokens-web-local.sh`: sobe o servidor real com
`MOCAMBO_REQUIRE_AUTH=1` e a identidade humana simulada como em
produção (cabeçalho `Remote-User` a partir do loopback, que a
config padrão já trata como proxy confiável — é assim que a
bancada simula a Authelia) e exercita o aceite do #110:

1. cria pela CLI um token da usuária antes de subir (semente);
2. cria um token `rw` pela rota web e captura o valor exibido
   uma vez;
3. usa o token web como senha Basic (`usuária:token`) num PUT
   WebDAV e confere o arquivo no servidor por listagem e sha256;
4. a listagem web mostra o token novo E o da CLI, e o
   `list-service-tokens` da CLI mostra o da web (loja única nos
   dois sentidos);
5. revoga o token web pela web: o uso seguinte é `401`;
6. as rotas de administração autenticadas COM um token de
   serviço são recusadas (`403`);
7. recarregar `GET /tokens` e a listagem não expõe nenhum token
   em claro.

Os testes Rust de `tests/service_tokens_web_test.rs` cobrem o
contrato das rotas (criar/listar/revogar, escopo por usuária,
recusa de identidade-token, auditoria das ações e a página
servida com o formulário e o aviso de exibição única).
