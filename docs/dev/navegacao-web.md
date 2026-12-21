# Navegação web do espaço (#95)

Contrato permanente da interface web de navegação de diretórios
servida pelo próprio servidor Mocambo. Vale para a página em `/`
(e `/ui`), para `GET /api/files` e para `GET /raw/{caminho}`.

## Estado de fato (conferido em 2026-12-21, contra servidor local)

A página existe desde o #8 e o esqueleto do MVP já estava de pé —
o corpo do #95 partiu da premissa de que só existia o `/conflitos`,
que a conferência ao vivo desmentiu. Provado contra o servidor
rodando, antes de qualquer mudança deste ticket:

- `GET /` devolve a página (200, `text/html`), que navega via
  `GET /api/files` com breadcrumb e abre download/preview via
  `GET /raw`;
- `GET /api/files?path=/Pasta` lista os filhos com o JSON completo:
  `name`, `path`, `is_dir`, `size`, `modified`, `mime_type`,
  `favorite`;
- `GET /raw/Pasta/nota.md` devolve os bytes idênticos ao arquivo
  semeado (sha256 confere);
- diretório vazio devolve `[]` com 200, e a página mostra o estado
  vazio sem erro.

## O que faltava pro MVP do #95 (e este ticket entrega)

1. **Metadados visíveis**: o cartão de cada item mostra nome,
   tamanho, **modificado em** (data/hora legível) e **tipo**
   (o `mime_type` da API; pasta aparece como pasta). A API já
   mandava tudo; a página é que não renderizava `modified` nem
   o tipo.
2. **Preview de texto/Markdown**: arquivo `text/*` ou `.md` abre
   no modal com o conteúdo buscado de `/raw` (texto puro escapado,
   sem interpretar HTML do arquivo), além do link de download.
   Imagem e vídeo seguem com preview direto de `/raw`.
3. **Download sempre à mão**: o modal de preview de qualquer tipo
   oferece o link de download via `/raw` — inclusive imagem, que
   antes só tinha o preview.

## Contrato

- A página **reusa** `GET /api/files` e `GET /raw`; nenhuma rota
  paralela de listagem ou download nasce neste ticket.
- A autenticação é a mesma das outras telas do servidor
  (identidade do proxy confiável/Authelia, como o `/conflitos`):
  a página não inventa login próprio.
- Conteúdo de arquivo exibido em preview é **sempre escapado**:
  preview nunca vira vetor de HTML/JS do próprio espaço.
- Diretório vazio é estado normal: lista vazia, mensagem clara,
  nenhum erro.
- Fora do contrato (fatia posterior, ticket próprio): upload pela
  web, mover/renomear, edição. Apagar e favoritar que já existiam
  na página seguem como estão.

## Prova de aceite

`scripts/e2e-webui-local.sh`: sobe o servidor real com espaço
semeado (pasta com Markdown, arquivo na raiz, pasta vazia), abre a
página, navega pela API até a pasta, baixa o arquivo por `/raw` e
confere o sha256 dos bytes, e confirma o estado vazio sem erro —
o mesmo espírito da prova do #97: exercitar de verdade, não só
teste unitário de rota. Os testes Rust de `tests/web_ui_test.rs`
cobrem o contrato da página servida (metadados renderizados e
preview de texto presentes no HTML).
