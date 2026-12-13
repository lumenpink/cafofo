# Mocambo Mobile

Cliente móvel soberano em Flutter para **Mocambo** (Android & iOS).

## Funcionalidades
- **Linha do Tempo Fluida**: Galeria de fotos e vídeos organizada cronologicamente.
- **Remoção Automática de 90 Dias (configurável por dispositivo)**: Libera espaço local só após verificação prévia de existência e integridade no servidor (SHA-256 local e checagem com `HEAD /api/files/check/{hash}`); sem confirmação, não apaga e registra o motivo. Pasta fixada nunca entra na remoção automática.
- **Busca Semântica & FTS5**: Pesquisa em linguagem natural por texto em documentos e características visuais em imagens (CLIP).
- **Sincronização Segura**: Upload em segundo plano via WebDAV sem perda de dados.
