use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Json, Response};
use serde::{Deserialize, Serialize};
use std::fs;
use std::time::UNIX_EPOCH;
use tokio_util::io::ReaderStream;

use crate::api::AppState;
use crate::auth::{audit_access, extract_identity, PeerIp};
use crate::webdav::SHARED_MOUNT_NAME;

#[derive(Debug, Deserialize)]
pub struct ListFilesQuery {
    pub path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct FileItem {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
    pub mime_type: String,
    /// Favorito (#66): mantém no dispositivo indefinidamente.
    pub favorite: bool,
}

pub async fn web_ui_handler() -> Response {
    let html = WEB_UI_HTML;
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(
        "Content-Security-Policy",
        HeaderValue::from_static("default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:;"),
    );
    (StatusCode::OK, headers, html).into_response()
}

pub async fn list_files_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    Query(query): Query<ListFilesQuery>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };

    audit_access(
        &state.db,
        &identity,
        "GET /api/files",
        query.path.as_deref(),
    );

    let user_root = match state.config.ensure_user_dirs(&identity.user_id) {
        Ok(p) => p,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Erro ao preparar diretório",
            )
                .into_response()
        }
    };
    let _ = state.config.pipelines.ensure_user_pipeline_dirs(&user_root);

    let req_path = query.path.unwrap_or_else(|| "/".to_string());

    // Prevenção contra Directory Traversal
    if req_path.contains("..") {
        return (StatusCode::BAD_REQUEST, "Caminho inválido").into_response();
    }

    let clean_rel = req_path.trim_matches('/');

    if clean_rel == SHARED_MOUNT_NAME {
        let shares = match state
            .db
            .list_accessible_shared_folders(&identity.user_id, &identity.groups)
        {
            Ok(s) => s,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Erro ao listar compartilhamentos",
                )
                    .into_response()
            }
        };
        let items: Vec<FileItem> = shares
            .into_iter()
            .filter(|sf| state.config.shared_dir(&sf.slug).is_dir())
            .map(|sf| FileItem {
                name: sf.slug.clone(),
                path: format!("/{}/{}", SHARED_MOUNT_NAME, sf.slug),
                is_dir: true,
                size: 0,
                modified: (sf.created_at / 1000).max(0) as u64,
                mime_type: "inode/directory".to_string(),
                favorite: false,
            })
            .collect();
        return (StatusCode::OK, Json(items)).into_response();
    }

    let (base_root, rel_in_root, virtual_prefix) = if let Some(after_shared) =
        clean_rel.strip_prefix(&format!("{}/", SHARED_MOUNT_NAME))
    {
        let mut split = after_shared.splitn(2, '/');
        let slug = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("");
        match state
            .db
            .resolve_shared_folder_permission(slug, &identity.user_id, &identity.groups)
        {
            Ok(Some(_)) => (
                state.config.shared_dir(slug),
                rest.to_string(),
                format!("{}/{}", SHARED_MOUNT_NAME, slug),
            ),
            Ok(None) => return (StatusCode::FORBIDDEN, "Acesso proibido").into_response(),
            Err(_) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, "Erro ao validar ACL").into_response()
            }
        }
    } else {
        (user_root, clean_rel.to_string(), String::new())
    };

    let target_dir = if rel_in_root.is_empty() {
        base_root.clone()
    } else {
        base_root.join(&rel_in_root)
    };

    // Validar se o target_dir está contido na raiz autorizada
    if let (Ok(canon_target), Ok(canon_root)) =
        (target_dir.canonicalize(), base_root.canonicalize())
    {
        if !canon_target.starts_with(&canon_root) {
            return (StatusCode::FORBIDDEN, "Acesso proibido").into_response();
        }
    } else if !target_dir.exists() {
        return (StatusCode::NOT_FOUND, "Diretório não encontrado").into_response();
    }

    let favorites: std::collections::HashSet<String> = state
        .db
        .list_favorites(&identity.user_id)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut items = Vec::new();
    let entries = match fs::read_dir(&target_dir) {
        Ok(e) => e,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Erro ao ler diretório").into_response()
        }
    };

    let rel_prefix = match (virtual_prefix.is_empty(), rel_in_root.is_empty()) {
        (true, true) => String::new(),
        (true, false) => rel_in_root.clone(),
        (false, true) => virtual_prefix.clone(),
        (false, false) => format!("{}/{}", virtual_prefix, rel_in_root),
    };

    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().to_string();
        if file_name.starts_with('.') {
            continue;
        }

        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => continue,
        };

        let is_dir = file_type.is_dir();
        let metadata = entry.metadata().ok();
        let size = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
        let modified = metadata
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let item_rel = if rel_prefix.is_empty() {
            format!("/{}", file_name)
        } else {
            format!("/{}/{}", rel_prefix.trim_end_matches('/'), file_name)
        };

        let mime_type = if is_dir {
            "inode/directory".to_string()
        } else {
            mime_guess::from_path(entry.path())
                .first_or_octet_stream()
                .to_string()
        };

        let favorite = !is_dir && favorites.contains(item_rel.trim_start_matches('/'));
        items.push(FileItem {
            name: file_name,
            path: item_rel,
            is_dir,
            size,
            modified,
            mime_type,
            favorite,
        });
    }

    if clean_rel.is_empty() {
        if let Ok(shares) = state
            .db
            .list_accessible_shared_folders(&identity.user_id, &identity.groups)
        {
            if !shares.is_empty() {
                items.push(FileItem {
                    name: SHARED_MOUNT_NAME.to_string(),
                    path: format!("/{}", SHARED_MOUNT_NAME),
                    is_dir: true,
                    size: 0,
                    modified: 0,
                    mime_type: "inode/directory".to_string(),
                    favorite: false,
                });
            }
        }
    }

    // Ordenar: pastas primeiro, depois alfabético
    items.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    (StatusCode::OK, Json(items)).into_response()
}

pub async fn raw_file_handler(
    State(state): State<AppState>,
    PeerIp(peer_ip): PeerIp,
    headers: HeaderMap,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Response {
    let identity = match extract_identity(
        &state.config,
        &state.db,
        state.oidc.as_deref(),
        peer_ip,
        &headers,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return err.into_http_response(),
    };

    audit_access(&state.db, &identity, "GET /raw", Some(&path));

    if path.contains("..") {
        return (StatusCode::BAD_REQUEST, "Caminho inválido").into_response();
    }

    let clean_rel = path.trim_matches('/');
    if clean_rel == SHARED_MOUNT_NAME {
        return (StatusCode::FORBIDDEN, "Acesso proibido").into_response();
    }

    let (base_root, rel_in_root) = if let Some(after_shared) =
        clean_rel.strip_prefix(&format!("{}/", SHARED_MOUNT_NAME))
    {
        let mut split = after_shared.splitn(2, '/');
        let slug = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("");
        match state
            .db
            .resolve_shared_folder_permission(slug, &identity.user_id, &identity.groups)
        {
            Ok(Some(_)) => (state.config.shared_dir(slug), rest.to_string()),
            Ok(None) => return (StatusCode::FORBIDDEN, "Acesso proibido").into_response(),
            Err(_) => {
                return (StatusCode::INTERNAL_SERVER_ERROR, "Erro ao validar ACL").into_response()
            }
        }
    } else {
        (
            state.config.user_dir(&identity.user_id),
            clean_rel.to_string(),
        )
    };

    let file_path = base_root.join(&rel_in_root);

    // Validação canônica
    let canon_root = match base_root.canonicalize() {
        Ok(r) => r,
        Err(_) => return (StatusCode::NOT_FOUND, "Arquivo não encontrado").into_response(),
    };

    let canon_file = match file_path.canonicalize() {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "Arquivo não encontrado").into_response(),
    };

    if !canon_file.starts_with(&canon_root) || !canon_file.is_file() {
        return (StatusCode::FORBIDDEN, "Acesso proibido").into_response();
    }

    let mime = mime_guess::from_path(&canon_file)
        .first_or_octet_stream()
        .to_string();

    let file = match tokio::fs::File::open(&canon_file).await {
        Ok(f) => f,
        Err(_) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, "Erro ao abrir arquivo").into_response()
        }
    };

    let len = match file.metadata().await {
        Ok(m) => m.len(),
        Err(_) => 0,
    };

    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let mut headers = HeaderMap::new();
    if let Ok(val) = HeaderValue::from_str(&mime) {
        headers.insert(CONTENT_TYPE, val);
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from(len));

    (StatusCode::OK, headers, body).into_response()
}

const WEB_UI_HTML: &str = r#"<!DOCTYPE html>
<html lang="pt-BR">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Cafofo — Cofre Soberano</title>
  <style>
    :root {
      --bg: #0c0e12;
      --card-bg: #141720;
      --border: #222736;
      --accent: #00e699;
      --accent-hover: #00ffaa;
      --amber: #ffd700;
      --text: #e6edf3;
      --text-muted: #8b949e;
      --danger: #ff5555;
    }
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body {
      background: var(--bg);
      color: var(--text);
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, Helvetica, Arial, sans-serif;
      min-height: 100vh;
      display: flex;
      flex-direction: column;
    }
    header {
      background: var(--card-bg);
      border-bottom: 1px solid var(--border);
      padding: 1rem 1.5rem;
      display: flex;
      flex-wrap: wrap;
      align-items: center;
      justify-content: space-between;
      gap: 1rem;
    }
    .brand {
      display: flex;
      align-items: center;
      gap: 0.75rem;
      font-weight: 700;
      font-size: 1.25rem;
      letter-spacing: -0.5px;
      color: var(--accent);
    }
    .brand span { color: var(--text); font-weight: 400; font-size: 0.9rem; }
    .search-box {
      display: flex;
      align-items: center;
      background: var(--bg);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 0.35rem 0.75rem;
      width: 100%;
      max-width: 480px;
    }
    .search-box input {
      background: transparent;
      border: none;
      outline: none;
      color: var(--text);
      width: 100%;
      font-size: 0.95rem;
    }
    .search-box button {
      background: var(--accent);
      border: none;
      color: #000;
      font-weight: 600;
      padding: 0.35rem 0.75rem;
      border-radius: 6px;
      cursor: pointer;
      transition: background 0.2s;
    }
    .search-box button:hover { background: var(--accent-hover); }
    main {
      flex: 1;
      padding: 1.5rem;
      max-width: 1400px;
      margin: 0 auto;
      width: 100%;
    }
    .breadcrumbs {
      display: flex;
      align-items: center;
      gap: 0.5rem;
      font-size: 0.9rem;
      color: var(--text-muted);
      margin-bottom: 1.25rem;
      font-family: monospace;
    }
    .breadcrumbs a {
      color: var(--accent);
      text-decoration: none;
      cursor: pointer;
    }
    .breadcrumbs a:hover { text-decoration: underline; }
    .grid {
      display: grid;
      grid-template-columns: repeat(auto-fill, minmax(180px, 1fr));
      gap: 1rem;
    }
    .item-card {
      background: var(--card-bg);
      border: 1px solid var(--border);
      border-radius: 10px;
      padding: 1rem;
      display: flex;
      flex-direction: column;
      align-items: center;
      text-align: center;
      cursor: pointer;
      transition: transform 0.15s, border-color 0.15s;
    }
    .item-card:hover {
      transform: translateY(-2px);
      border-color: var(--accent);
    }
    .item-icon {
      font-size: 2.5rem;
      margin-bottom: 0.5rem;
    }
    .item-thumb {
      width: 100%;
      height: 120px;
      object-fit: cover;
      border-radius: 6px;
      margin-bottom: 0.5rem;
    }
    .item-name {
      font-size: 0.85rem;
      font-weight: 500;
      word-break: break-word;
      color: var(--text);
      max-height: 2.4em;
      overflow: hidden;
    }
    .item-meta {
      font-size: 0.75rem;
      color: var(--text-muted);
      margin-top: 0.25rem;
    }
    /* Modal Lightbox */
    .modal {
      display: none;
      position: fixed;
      inset: 0;
      background: rgba(0, 0, 0, 0.85);
      backdrop-filter: blur(4px);
      align-items: center;
      justify-content: center;
      z-index: 1000;
      padding: 1.5rem;
    }
    .modal.active { display: flex; }
    .modal-content {
      background: var(--card-bg);
      border: 1px solid var(--border);
      border-radius: 12px;
      max-width: 90vw;
      max-height: 90vh;
      display: flex;
      flex-direction: column;
      overflow: hidden;
    }
    .modal-header {
      padding: 0.75rem 1rem;
      border-bottom: 1px solid var(--border);
      display: flex;
      justify-content: space-between;
      align-items: center;
    }
    .modal-body {
      padding: 1rem;
      overflow: auto;
      display: flex;
      align-items: center;
      justify-content: center;
    }
    .modal-body img {
      max-width: 100%;
      max-height: 75vh;
      border-radius: 6px;
    }
    .close-btn {
      background: transparent;
      border: none;
      color: var(--text-muted);
      font-size: 1.5rem;
      cursor: pointer;
    }
    .close-btn:hover { color: var(--danger); }
  </style>
</head>
<body>
  <header>
    <div class="brand">
      CAFOFO
      <span>Cofre Soberano & WebDAV</span>
    </div>
    <nav><a href="/conflitos" style="color: var(--accent);">Conflitos</a> · <a href="/tokens" style="color: var(--accent);">Tokens</a></nav>
    <div class="search-box">
      <input type="text" id="search-input" placeholder="Buscar texto (FTS5) ou imagens semânticas...">
      <button id="search-btn">Buscar</button>
    </div>
  </header>

  <main>
    <div class="breadcrumbs" id="breadcrumbs">/</div>
    <div class="grid" id="file-grid">
      <p style="color: var(--text-muted);">Carregando cofre...</p>
    </div>
  </main>

  <div class="modal" id="preview-modal">
    <div class="modal-content">
      <div class="modal-header">
        <span id="modal-title" style="font-weight: 600;">Visualização</span>
        <button class="close-btn" id="modal-close">&times;</button>
      </div>
      <div class="modal-body" id="modal-body"></div>
      <div style="padding: 0.75rem 1rem; border-top: 1px solid var(--border);">
        <a id="modal-download" href='#' download="" style="color: var(--accent);">⬇ Baixar arquivo</a>
      </div>
    </div>
  </div>

  <script>
    let currentPath = '/';

    function escapeHtml(str) {
      return String(str)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;');
    }

    function formatBytes(bytes) {
      if (!bytes || bytes === 0) return '0 B';
      const k = 1024;
      const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
      const i = Math.floor(Math.log(bytes) / Math.log(k));
      return parseFloat((bytes / Math.pow(k, i)).toFixed(1)) + ' ' + sizes[i];
    }

    // "Modificado em" legível (#95): a API manda epoch em segundos.
    function formatModified(modified) {
      if (!modified) return '';
      return new Date(modified * 1000).toLocaleString('pt-BR');
    }

    async function loadDirectory(path) {
      currentPath = path;
      updateBreadcrumbs(path);
      const grid = document.getElementById('file-grid');
      grid.innerHTML = '<p style="color: var(--text-muted);">Carregando...</p>';

      try {
        const res = await fetch('/api/files?path=' + encodeURIComponent(path));
        if (!res.ok) throw new Error('Falha ao carregar diretório');
        const items = await res.json();

        if (items.length === 0) {
          grid.innerHTML = '<p style="color: var(--text-muted); grid-column: 1/-1;">Pasta vazia. Envie arquivos via WebDAV!</p>';
          return;
        }

        grid.innerHTML = '';
        items.forEach(item => {
          const card = document.createElement('div');
          card.className = 'item-card';

          const isImg = item.mime_type.startsWith('image/');
          let iconHtml = '<div class="item-icon">' + (item.is_dir ? '📁' : (isImg ? '🖼️' : '📄')) + '</div>';
          if (isImg) {
            iconHtml = `<img class="item-thumb" src="/raw${encodeURI(item.path)}" loading="lazy" alt="${escapeHtml(item.name)}">`;
          }

          const trashHtml = item.is_dir ? '' :
            `<button class="del-btn" title="Apagar em todos os dispositivos" style="background:none;border:none;font-size:1.1rem;cursor:pointer;color:var(--danger);">🗑</button>`;
          const starHtml = item.is_dir ? '' :
            `<button class="fav-btn" title="${item.favorite ? 'Desfavoritar' : 'Favoritar (mantém no dispositivo)'}" style="background:none;border:none;font-size:1.2rem;cursor:pointer;color:${item.favorite ? 'var(--amber)' : 'var(--text-muted)'};">${item.favorite ? '★' : '☆'}</button>`;
          card.innerHTML = `
            ${iconHtml}
            <div class="item-name">${escapeHtml(item.name)}</div>
            <div class="item-meta">${item.is_dir ? 'Pasta' : formatBytes(item.size) + ' · ' + escapeHtml(item.mime_type)}</div>
            ${item.modified ? '<div class="item-meta">' + formatModified(item.modified) + '</div>' : ''}
            <div>${starHtml}${trashHtml}</div>
          `;
          const delBtn = card.querySelector('.del-btn');
          if (delBtn) {
            delBtn.onclick = async (ev) => {
              ev.stopPropagation();
              const rel = item.path.replace(/^\//, '');
              if (!confirm('Apagar "' + item.name + '" do servidor e de TODOS os dispositivos?\n\nIsto é diferente de remover só deste aparelho: some de todo lugar e não tem volta.')) return;
              const res = await fetch('/api/sync/files/' + rel.split('/').map(encodeURIComponent).join('/') + '?confirm=all&device_id=web', { method: 'DELETE' });
              if (res.ok) loadDirectory(currentPath);
              else alert('Falhou ao apagar: ' + res.status);
            };
          }
          const favBtn = card.querySelector('.fav-btn');
          if (favBtn) {
            favBtn.onclick = async (ev) => {
              ev.stopPropagation();
              const rel = item.path.replace(/^\//, '');
              const res = item.favorite
                ? await fetch('/api/sync/favorites?path=' + encodeURIComponent(rel), { method: 'DELETE' })
                : await fetch('/api/sync/favorites', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ path: rel }) });
              if (res.ok) loadDirectory(currentPath);
              else alert('Falhou ao favoritar: ' + res.status);
            };
          }

          card.onclick = () => {
            if (item.is_dir) {
              loadDirectory(item.path);
            } else {
              openPreview(item);
            }
          };

          grid.appendChild(card);
        });
      } catch (e) {
        grid.innerHTML = '<p style="color: var(--danger);">Erro: ' + escapeHtml(e.message) + '</p>';
      }
    }

    function updateBreadcrumbs(path) {
      const el = document.getElementById('breadcrumbs');
      const parts = path.split('/').filter(Boolean);
      let html = '<a onclick="loadDirectory(\'/\')">raiz</a>';
      let acc = '';
      parts.forEach((p, idx) => {
        acc += '/' + p;
        const target = acc;
        html += ' / <a onclick="loadDirectory(\'' + target + '\')">' + escapeHtml(p) + '</a>';
      });
      el.innerHTML = html;
    }

    function openPreview(item) {
      const modal = document.getElementById('preview-modal');
      const title = document.getElementById('modal-title');
      const body = document.getElementById('modal-body');

      title.textContent = item.name;
      body.innerHTML = '';

      // Download sempre à mão, para qualquer tipo (#95).
      const download = document.getElementById('modal-download');
      download.href = '/raw' + encodeURI(item.path);
      download.setAttribute('download', item.name);

      const lowerName = item.name.toLowerCase();
      const isText = item.mime_type.startsWith('text/') ||
        item.mime_type === 'text/markdown' ||
        lowerName.endsWith('.md') || lowerName.endsWith('.markdown');

      if (item.mime_type.startsWith('image/')) {
        body.innerHTML = `<img src="/raw${encodeURI(item.path)}" alt="${escapeHtml(item.name)}">`;
      } else if (item.mime_type.startsWith('video/')) {
        body.innerHTML = `<video controls autoplay style="max-width: 100%; max-height: 75vh;"><source src="/raw${encodeURI(item.path)}" type="${item.mime_type}"></video>`;
      } else if (isText) {
        // Preview de texto/Markdown (#95): conteúdo de /raw sempre
        // escapado — preview nunca interpreta HTML do arquivo.
        body.innerHTML = '<p style="color: var(--text-muted);">Carregando texto...</p>';
        fetch('/raw' + encodeURI(item.path))
          .then(r => {
            if (!r.ok) throw new Error('HTTP ' + r.status);
            return r.text();
          })
          .then(text => {
            body.innerHTML = '<pre style="white-space: pre-wrap; word-break: break-word; max-width: 80ch; text-align: left;">' + escapeHtml(text) + '</pre>';
          })
          .catch(e => {
            body.innerHTML = '<p style="color: var(--danger);">Erro ao carregar o texto: ' + escapeHtml(e.message) + '</p>';
          });
      } else {
        body.innerHTML = `<p style="padding: 2rem;">Este tipo de arquivo não tem preview — baixe pelo link abaixo do modal.</p>`;
      }

      modal.classList.add('active');
    }

    document.getElementById('modal-close').onclick = () => {
      document.getElementById('preview-modal').classList.remove('active');
    };

    document.getElementById('search-btn').onclick = async () => {
      const q = document.getElementById('search-input').value.trim();
      if (!q) {
        loadDirectory(currentPath);
        return;
      }
      const grid = document.getElementById('file-grid');
      grid.innerHTML = '<p style="color: var(--text-muted);">Buscando nos índices FTS5 e vetores...</p>';
      try {
        const res = await fetch('/api/search?q=' + encodeURIComponent(q));
        if (!res.ok) throw new Error('Falha na busca');
        const results = await res.json();
        if (results.length === 0) {
          grid.innerHTML = '<p style="color: var(--text-muted); grid-column: 1/-1;">Nenhum resultado encontrado para "' + escapeHtml(q) + '".</p>';
          return;
        }
        grid.innerHTML = '';
        results.forEach(r => {
          const card = document.createElement('div');
          card.className = 'item-card';
          card.innerHTML = `
            <div class="item-icon">🔍</div>
            <div class="item-name">${escapeHtml(r.file_path || r.title || 'Arquivo')}</div>
            <div class="item-meta">Score: ${r.score ? r.score.toFixed(2) : '1.0'}</div>
          `;
          card.onclick = () => {
            const rawPath = r.file_path.startsWith('/') ? r.file_path : '/' + r.file_path;
            openPreview({ name: r.file_path, path: rawPath, mime_type: 'application/octet-stream' });
          };
          grid.appendChild(card);
        });
      } catch (e) {
        grid.innerHTML = '<p style="color: var(--danger);">Erro na busca: ' + escapeHtml(e.message) + '</p>';
      }
    };

    document.getElementById('search-input').onkeydown = (e) => {
      if (e.key === 'Enter') document.getElementById('search-btn').click();
    };

    loadDirectory('/');
  </script>
</body>
</html>
"#;

/// Tela de conflitos (#60): o que colidiu, qual venceu e por quê,
/// baixar perdedora, restaurar, descartar. Dados via /api/sync/conflicts.
pub async fn conflicts_page_handler() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    (StatusCode::OK, headers, CONFLICTS_HTML).into_response()
}

const CONFLICTS_HTML: &str = r#"<!DOCTYPE html>
<html lang="pt-BR">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Cafofo — Conflitos</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 2rem; }
  table { border-collapse: collapse; width: 100%; }
  th, td { border: 1px solid #8884; padding: .5rem; text-align: left; vertical-align: top; }
  button { margin-right: .4rem; cursor: pointer; }
  .muted { opacity: .7; font-size: .9em; }
</style>
</head>
<body>
<h1>Conflitos</h1>
<p>Em conflito vence o horário de edição declarado mais recente.
A cópia perdedora fica só aqui no servidor — nada de arquivo de
conflito nos dispositivos. <a href="/">Voltar ao cofre</a></p>
<div id="lista">Carregando...</div>
<script>
function fmt(ms) { return ms ? new Date(ms).toLocaleString('pt-BR') : '-'; }
function esc(s) { return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;'); }
async function acao(id, verbo) {
  if (verbo === 'discard' && !confirm('Descartar a cópia perdedora? Não dá para desfazer.')) return;
  const res = await fetch('/api/sync/conflicts/' + id + '/' + verbo, { method: 'POST' });
  if (!res.ok) alert('Falhou: ' + res.status);
  carregar();
}
async function carregar() {
  const res = await fetch('/api/sync/conflicts');
  const data = await res.json();
  const el = document.getElementById('lista');
  if (!data.conflicts.length) { el.innerHTML = '<p>Nenhum conflito. 🎉</p>'; return; }
  let html = '<table><tr><th>Arquivo</th><th>Vencedora</th><th>Perdedora (só no servidor)</th><th>Status</th><th>Ações</th></tr>';
  for (const c of data.conflicts) {
    html += '<tr><td>' + esc(c.path) + (c.device_id ? '<div class="muted">dispositivo: ' + esc(c.device_id) + '</div>' : '') + '</td>'
      + '<td>editada ' + fmt(c.winner_declared_mtime) + '<div class="muted">chegou ' + fmt(c.winner_arrived_at) + '</div></td>'
      + '<td>editada ' + fmt(c.loser_declared_mtime) + '<div class="muted">chegou ' + fmt(c.loser_arrived_at) + '</div></td>'
      + '<td>' + esc(c.status) + '</td><td>'
      + (c.status === 'pending'
          ? '<a href="/api/sync/conflicts/' + c.id + '/loser"><button>Baixar perdedora</button></a>'
            + '<button onclick="acao(' + c.id + ',\'restore\')">Restaurar</button>'
            + '<button onclick="acao(' + c.id + ',\'discard\')">Descartar</button>'
          : '')
      + '</td></tr>';
  }
  el.innerHTML = html + '</table>';
}
carregar();
</script>
</body>
</html>"#;
