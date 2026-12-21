package `in`.twolp.mocambo

import android.database.Cursor
import android.database.MatrixCursor
import android.os.Build
import android.os.CancellationSignal
import android.os.Handler
import android.os.HandlerThread
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager
import android.provider.DocumentsContract
import android.provider.DocumentsProvider
import android.util.Base64
import android.webkit.MimeTypeMap
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.io.RandomAccessFile
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Mocambo no app de arquivos e no seletor padrão do Android
 * (ADR-006 decisão 5, #62): pasta fixada com cache integral,
 * resto sob demanda, mesma regra de conflito (#60) e tombstone
 * (#67) dos outros clientes.
 *
 * O seletor acorda este provedor sem abrir o app (sem engine
 * Flutter), então ele fala HTTP direto com o servidor e lê o
 * mesmo `config.json` que o app persiste. O canal de plataforma
 * só avisa mudança; não é caminho de dados.
 *
 * Consulta responde do snapshot local, sem esperar rede, e o
 * refresh é assíncrono, fora do caminho da consulta — contrato
 * em docs/dev/documents-provider.md (#98).
 */
class MocamboDocumentsProvider : DocumentsProvider() {

    private data class RemoteFile(
        val path: String,
        val sha256: String,
        val size: Long,
        val mtime: Long,
        val pinned: Boolean
    )

    private data class ServerConfig(
        val baseUrl: String,
        val username: String,
        val password: String
    )

    companion object {
        const val AUTHORITY = "in.twolp.mocambo.documents"
        private const val ROOT_ID = "mocambo"
        private const val ROOT_DOC_ID = "mocambo-root"

        // App e provedor são o mesmo dispositivo: mesmo device_id
        // que o cliente Dart já usa por padrão.
        private const val DEVICE_ID = "app"
        private const val MANIFEST_TTL_MS = 30_000L
        private val DEFAULT_ROOT_PROJECTION = arrayOf(
            DocumentsContract.Root.COLUMN_ROOT_ID,
            DocumentsContract.Root.COLUMN_DOCUMENT_ID,
            DocumentsContract.Root.COLUMN_TITLE,
            DocumentsContract.Root.COLUMN_SUMMARY,
            DocumentsContract.Root.COLUMN_FLAGS,
            DocumentsContract.Root.COLUMN_MIME_TYPES,
            DocumentsContract.Root.COLUMN_ICON
        )
        private val DEFAULT_DOCUMENT_PROJECTION = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            DocumentsContract.Document.COLUMN_FLAGS,
            DocumentsContract.Document.COLUMN_SIZE,
            DocumentsContract.Document.COLUMN_LAST_MODIFIED
        )
    }

    private val lock = Any()
    private val executor = Executors.newSingleThreadExecutor()
    private var handlerThread: HandlerThread? = null
    private var handler: Handler? = null

    @Volatile
    private var files: List<RemoteFile> = emptyList()

    @Volatile
    private var pinnedFolders: List<String> = emptyList()

    @Volatile
    private var localDirs: MutableSet<String> = mutableSetOf()

    // Escritas locais ainda não confirmadas no servidor. Só sobe
    // o que está aqui: cache sob-demanda velho nunca sobrescreve
    // versão nova do servidor por acidente.
    @Volatile
    private var pendingUploads: MutableSet<String> = mutableSetOf()

    @Volatile
    private var lastManifestFetchMs: Long = 0

    // Última falha de refresh, nomeada (#98): vira o resumo da
    // raiz, pra falha nunca ser silêncio. null = refresh bom
    // (ou nenhum ainda).
    @Volatile
    private var lastRefreshError: String? = null

    // Voo único do refresh assíncrono: com um já rodando,
    // consulta nenhuma agenda outro.
    private val refreshRunning = AtomicBoolean(false)

    override fun onCreate(): Boolean {
        loadState()
        handlerThread = HandlerThread("mocambo-documents").apply { start() }
        handler = Handler(handlerThread!!.looper)
        // Aquece o snapshot em segundo plano; quem consultar
        // recebe o que já existe, sem esperar rede (#98).
        requestRefresh()
        return true
    }

    // ---------- estado local ----------

    private fun stateDir(): File {
        val dir = File(context!!.filesDir, "mocambo-documents")
        if (!dir.exists()) dir.mkdirs()
        return dir
    }

    private fun cacheFile(path: String): File {
        var file = File(stateDir(), "files")
        for (part in path.split("/")) {
            file = File(file, part)
        }
        return file
    }

    private fun loadState() {
        try {
            val stateFile = File(stateDir(), "state.json")
            if (!stateFile.exists()) return
            val state = JSONObject(stateFile.readText())
            val manifest = state.optJSONObject("manifest")
            if (manifest != null) applyManifest(manifest)
            localDirs = jsonArrayToSet(state.optJSONArray("localDirs"))
            pendingUploads = jsonArrayToSet(state.optJSONArray("pendingUploads"))
        } catch (_: Exception) {
            // Estado ilegível não pode derrubar o seletor: começa
            // vazio e o próximo refresh reconstrói do servidor.
        }
    }

    private fun saveState(manifest: JSONObject?) {
        try {
            val stateFile = File(stateDir(), "state.json")
            val previous = if (stateFile.exists()) {
                try {
                    JSONObject(stateFile.readText())
                } catch (_: Exception) {
                    JSONObject()
                }
            } else {
                JSONObject()
            }
            if (manifest != null) previous.put("manifest", manifest)
            previous.put("localDirs", JSONArray(localDirs.toList()))
            previous.put("pendingUploads", JSONArray(pendingUploads.toList()))
            val tmp = File(stateDir(), "state.json.tmp")
            tmp.writeText(previous.toString())
            tmp.renameTo(stateFile)
        } catch (_: Exception) {
            // Persistência é otimização offline, não pré-condição.
        }
    }

    private fun jsonArrayToSet(array: JSONArray?): MutableSet<String> {
        val set = mutableSetOf<String>()
        if (array != null) {
            for (i in 0 until array.length()) {
                array.optString(i).takeIf { it.isNotEmpty() }?.let { set.add(it) }
            }
        }
        return set
    }

    // ---------- configuração e HTTP ----------

    /** Mesmos caminhos que `AppConfig.defaultConfigFile` procura. */
    private fun serverConfig(): ServerConfig? {
        val ctx = context ?: return null
        val candidates = listOf(
            File(File(ctx.filesDir.parentFile, "app_flutter"), "config.json"),
            File(ctx.filesDir, "config.json")
        )
        for (candidate in candidates) {
            try {
                if (!candidate.exists()) continue
                val json = JSONObject(candidate.readText())
                val baseUrl = json.optString("serverUrl").trim().trimEnd('/')
                if (baseUrl.isEmpty()) continue
                return ServerConfig(
                    baseUrl,
                    json.optString("username"),
                    json.optString("password")
                )
            } catch (_: Exception) {
                continue
            }
        }
        return null
    }

    /** Espelha `ApiClient._headers` do Dart, sem esquema novo. */
    private fun authHeader(config: ServerConfig): String? {
        return when {
            config.username.isNotEmpty() && config.password.isNotEmpty() -> {
                val raw = "${config.username}:${config.password}"
                "Basic " + Base64.encodeToString(raw.toByteArray(Charsets.UTF_8), Base64.NO_WRAP)
            }
            config.password.isNotEmpty() -> "Bearer ${config.password}"
            else -> null
        }
    }

    private fun encodePath(path: String): String =
        path.split("/").joinToString("/") { segment ->
            val out = StringBuilder()
            for (byte in segment.toByteArray(Charsets.UTF_8)) {
                val c = byte.toInt().toChar()
                if (c.isLetterOrDigit() || c == '-' || c == '_' || c == '.' || c == '~') {
                    out.append(c)
                } else {
                    out.append(String.format("%%%02X", byte.toInt() and 0xFF))
                }
            }
            out.toString()
        }

    private fun http(
        config: ServerConfig,
        method: String,
        url: String,
        body: ByteArray? = null,
        headers: Map<String, String> = emptyMap()
    ): Pair<Int, ByteArray> {
        val connection = URL(url).openConnection() as HttpURLConnection
        try {
            connection.requestMethod = method
            connection.connectTimeout = 10_000
            connection.readTimeout = 60_000
            authHeader(config)?.let { connection.setRequestProperty("Authorization", it) }
            for ((name, value) in headers) connection.setRequestProperty(name, value)
            if (body != null) {
                connection.doOutput = true
                connection.setRequestProperty("Content-Length", body.size.toString())
                connection.outputStream.use { it.write(body) }
            }
            val status = connection.responseCode
            val stream = if (status in 200..299) connection.inputStream else connection.errorStream
            val bytes = stream?.readBytes() ?: ByteArray(0)
            return Pair(status, bytes)
        } finally {
            connection.disconnect()
        }
    }

    // ---------- manifesto, cache integral, pendências ----------

    private fun applyManifest(manifest: JSONObject) {
        pinnedFolders = jsonArrayToSet(manifest.optJSONArray("pinned")).toList()
        val parsed = mutableListOf<RemoteFile>()
        val array = manifest.optJSONArray("files")
        if (array != null) {
            for (i in 0 until array.length()) {
                val item = array.optJSONObject(i) ?: continue
                val path = item.optString("path")
                if (path.isEmpty()) continue
                parsed.add(
                    RemoteFile(
                        path = path,
                        sha256 = item.optString("sha256"),
                        size = item.optLong("size"),
                        mtime = item.optLong("mtime"),
                        pinned = item.optBoolean("pinned")
                    )
                )
            }
        }
        files = parsed
    }

    /**
     * Dispara o refresh em segundo plano e volta na hora (#98):
     * consulta do seletor nunca espera rede. Dentro do TTL ou com
     * um refresh já em voo, não agenda outro.
     */
    private fun requestRefresh() {
        val now = System.currentTimeMillis()
        if (now - lastManifestFetchMs < MANIFEST_TTL_MS) return
        if (!refreshRunning.compareAndSet(false, true)) return
        executor.execute {
            try {
                refresh(false)
            } finally {
                refreshRunning.set(false)
            }
        }
    }

    /** Nomeia a falha do refresh e acorda o seletor se ela mudou. */
    private fun failRefresh(detail: String) {
        if (lastRefreshError != detail) {
            lastRefreshError = detail
            notifyChanged(null)
        }
    }

    /**
     * Busca manifesto (com TTL), aplica tombstones, agenda cache
     * integral das fixadas e sobe pendências. Roda SÓ na thread do
     * executor, via requestRefresh — nunca no caminho de uma
     * consulta (#98). Sem rede: segue com o snapshot — offline é
     * caminho normal — mas a falha fica nomeada em lastRefreshError
     * e aparece no resumo da raiz; silêncio, nunca.
     */
    private fun refresh(force: Boolean) {
        synchronized(lock) {
            val now = System.currentTimeMillis()
            if (!force && now - lastManifestFetchMs < MANIFEST_TTL_MS) return
            lastManifestFetchMs = now
            val config = serverConfig()
            if (config == null) {
                failRefresh("servidor não configurado no app")
                return
            }
            try {
                val (status, bytes) = http(
                    config, "GET",
                    "${config.baseUrl}/api/sync/manifest?device_id=$DEVICE_ID"
                )
                if (status !in 200..299) {
                    failRefresh(
                        "o servidor respondeu HTTP $status ao buscar o manifesto"
                    )
                    return
                }
                val manifest = JSONObject(String(bytes, Charsets.UTF_8))
                applyManifest(manifest)
                val tombstones = mutableListOf<String>()
                val array = manifest.optJSONArray("tombstones")
                if (array != null) {
                    for (i in 0 until array.length()) {
                        array.optJSONObject(i)?.optString("path")
                            ?.takeIf { it.isNotEmpty() }
                            ?.let { tombstones.add(it) }
                    }
                }
                for (path in tombstones) {
                    cacheFile(path).delete()
                    pendingUploads.remove(path)
                }
                if (tombstones.isNotEmpty()) {
                    val payload = JSONObject()
                        .put("device_id", DEVICE_ID)
                        .put("paths", JSONArray(tombstones))
                    http(
                        config, "POST",
                        "${config.baseUrl}/api/sync/tombstones/ack",
                        payload.toString().toByteArray(Charsets.UTF_8),
                        mapOf("Content-Type" to "application/json")
                    )
                }
                saveState(manifest)
            } catch (e: Exception) {
                failRefresh(e.message ?: e.javaClass.simpleName)
                return
            }
            lastRefreshError = null
            executor.execute {
                downloadPinned()
                uploadPending()
            }
            // Manifesto novo no snapshot: acorda o seletor pra ele
            // consultar de novo e enxergar a árvore atualizada.
            notifyChanged(null)
        }
    }

    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { String.format("%02x", it.toInt() and 0xFF) }

    private fun downloadToCache(config: ServerConfig, path: String): Boolean {
        return try {
            val (status, bytes) = http(
                config, "GET", "${config.baseUrl}/dav/${encodePath(path)}"
            )
            if (status !in 200..299) return false
            val target = cacheFile(path)
            target.parentFile?.mkdirs()
            val tmp = File(target.parentFile, target.name + ".mocambo-tmp")
            tmp.writeBytes(bytes)
            tmp.renameTo(target)
            true
        } catch (_: Exception) {
            false
        }
    }

    /** Cache integral por pasta fixada, sem passar por cima de edição pendente. */
    private fun downloadPinned() {
        val config = serverConfig() ?: return
        for (file in files.filter { it.pinned }) {
            if (pendingUploads.contains(file.path)) continue
            val cached = cacheFile(file.path)
            val fresh = cached.exists() &&
                sha256Hex(cached.readBytes()) == file.sha256
            if (!fresh) downloadToCache(config, file.path)
        }
    }

    private fun uploadPending() {
        for (path in pendingUploads.toList()) {
            uploadPath(path)
        }
    }

    /**
     * Sobe uma pendência pela adjudicação do #60. Devolve true se
     * resolveu (gravou, perdeu para versão mais nova ou tombstone);
     * false se continua pendente por falta de rede.
     */
    private fun uploadPath(path: String): Boolean {
        val config = serverConfig() ?: return false
        val cached = cacheFile(path)
        if (!cached.exists()) {
            pendingUploads.remove(path)
            saveState(null)
            return true
        }
        val base = files.firstOrNull { it.path == path }?.sha256
        val headers = mutableMapOf(
            "x-mocambo-declared-mtime" to System.currentTimeMillis().toString(),
            "x-mocambo-device-id" to DEVICE_ID
        )
        if (!base.isNullOrEmpty()) headers["x-mocambo-base-sha256"] = base
        return try {
            val (status, _) = http(
                config, "PUT",
                "${config.baseUrl}/api/sync/files/${encodePath(path)}",
                cached.readBytes(), headers
            )
            when (status) {
                in 200..299 -> {
                    pendingUploads.remove(path)
                    saveState(null)
                    lastManifestFetchMs = 0
                    true
                }
                409 -> {
                    // Perdeu: vencedora volta para o cache (#60).
                    pendingUploads.remove(path)
                    downloadToCache(config, path)
                    saveState(null)
                    lastManifestFetchMs = 0
                    true
                }
                410 -> {
                    // Tombstone (#67): não ressuscita.
                    pendingUploads.remove(path)
                    cached.delete()
                    saveState(null)
                    true
                }
                else -> false
            }
        } catch (_: Exception) {
            false
        }
    }

    // ---------- árvore ----------

    private fun parentOf(path: String): String =
        path.substringBeforeLast("/", "")

    private fun nameOf(path: String): String =
        path.substringAfterLast("/")

    private fun dirs(): Set<String> {
        val result = mutableSetOf<String>()
        fun addWithParents(path: String, includeSelf: Boolean) {
            var current = if (includeSelf) path else parentOf(path)
            while (current.isNotEmpty()) {
                result.add(current)
                current = parentOf(current)
            }
        }
        for (file in files) addWithParents(file.path, false)
        for (dir in localDirs) addWithParents(dir, true)
        for (pin in pinnedFolders) addWithParents(pin, true)
        for (pending in pendingUploads) addWithParents(pending, false)
        return result
    }

    private fun isPinned(path: String): Boolean =
        pinnedFolders.any { pin -> path == pin || path.startsWith("$pin/") }

    private fun mimeTypeOf(path: String): String {
        val extension = path.substringAfterLast(".", "").lowercase()
        if (extension.isEmpty()) return "application/octet-stream"
        return MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension)
            ?: "application/octet-stream"
    }

    private fun addDocumentRow(cursor: MatrixCursor, path: String) {
        val row = cursor.newRow()
        if (path == ROOT_DOC_ID) {
            row.add(DocumentsContract.Document.COLUMN_DOCUMENT_ID, ROOT_DOC_ID)
            row.add(DocumentsContract.Document.COLUMN_DISPLAY_NAME, "Mocambo")
            row.add(
                DocumentsContract.Document.COLUMN_MIME_TYPE,
                DocumentsContract.Document.MIME_TYPE_DIR
            )
            row.add(
                DocumentsContract.Document.COLUMN_FLAGS,
                DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE
            )
            row.add(DocumentsContract.Document.COLUMN_SIZE, 0L)
            row.add(DocumentsContract.Document.COLUMN_LAST_MODIFIED, 0L)
            return
        }
        val file = files.firstOrNull { it.path == path }
        val cached = cacheFile(path)
        val isDir = file == null && dirs().contains(path)
        val flags = if (isDir) {
            DocumentsContract.Document.FLAG_DIR_SUPPORTS_CREATE
        } else {
            DocumentsContract.Document.FLAG_SUPPORTS_WRITE or
                DocumentsContract.Document.FLAG_SUPPORTS_DELETE or
                DocumentsContract.Document.FLAG_SUPPORTS_RENAME
        }
        row.add(DocumentsContract.Document.COLUMN_DOCUMENT_ID, path)
        row.add(DocumentsContract.Document.COLUMN_DISPLAY_NAME, nameOf(path))
        row.add(
            DocumentsContract.Document.COLUMN_MIME_TYPE,
            if (isDir) DocumentsContract.Document.MIME_TYPE_DIR else mimeTypeOf(path)
        )
        row.add(DocumentsContract.Document.COLUMN_FLAGS, flags)
        row.add(
            DocumentsContract.Document.COLUMN_SIZE,
            when {
                isDir -> 0L
                cached.exists() -> cached.length()
                else -> file?.size ?: 0L
            }
        )
        row.add(DocumentsContract.Document.COLUMN_LAST_MODIFIED, file?.mtime ?: 0L)
    }

    private fun exists(path: String): Boolean =
        path == ROOT_DOC_ID ||
            files.any { it.path == path } ||
            dirs().contains(path) ||
            (pendingUploads.contains(path) && cacheFile(path).exists())

    private fun notifyChanged(parentPath: String?) {
        val resolver = context?.contentResolver ?: return
        resolver.notifyChange(DocumentsContract.buildRootsUri(AUTHORITY), null)
        val parentDocId = if (parentPath.isNullOrEmpty()) ROOT_DOC_ID else parentPath
        resolver.notifyChange(
            DocumentsContract.buildChildDocumentsUri(AUTHORITY, parentDocId), null
        )
    }

    // ---------- DocumentsProvider ----------

    override fun queryRoots(projection: Array<out String>?): Cursor {
        requestRefresh()
        val cursor = MatrixCursor(projection ?: DEFAULT_ROOT_PROJECTION)
        val configured = serverConfig() != null
        val error = lastRefreshError
        val row = cursor.newRow()
        row.add(DocumentsContract.Root.COLUMN_ROOT_ID, ROOT_ID)
        row.add(DocumentsContract.Root.COLUMN_DOCUMENT_ID, ROOT_DOC_ID)
        row.add(DocumentsContract.Root.COLUMN_TITLE, "Mocambo")
        row.add(
            DocumentsContract.Root.COLUMN_SUMMARY,
            when {
                !configured -> "Configure o servidor no app Mocambo"
                // Falha de refresh é estado visível (#98): o resumo
                // da raiz nomeia o problema, nunca silêncio.
                error != null -> "Sem conexão com o servidor: $error"
                else -> "Depósito Mocambo"
            }
        )
        row.add(
            DocumentsContract.Root.COLUMN_FLAGS,
            DocumentsContract.Root.FLAG_SUPPORTS_CREATE or
                DocumentsContract.Root.FLAG_SUPPORTS_IS_CHILD
        )
        row.add(DocumentsContract.Root.COLUMN_MIME_TYPES, "*/*")
        row.add(DocumentsContract.Root.COLUMN_ICON, R.mipmap.ic_launcher)
        return cursor
    }

    override fun queryDocument(documentId: String, projection: Array<out String>?): Cursor {
        requestRefresh()
        if (!exists(documentId)) {
            throw FileNotFoundException("documento não encontrado: $documentId")
        }
        val cursor = MatrixCursor(projection ?: DEFAULT_DOCUMENT_PROJECTION)
        addDocumentRow(cursor, documentId)
        return cursor
    }

    override fun queryChildDocuments(
        parentDocumentId: String,
        projection: Array<out String>?,
        sortOrder: String?
    ): Cursor {
        requestRefresh()
        val parent = if (parentDocumentId == ROOT_DOC_ID) "" else parentDocumentId
        if (parent.isNotEmpty() && !dirs().contains(parent)) {
            throw FileNotFoundException("pasta não encontrada: $parentDocumentId")
        }
        val children = sortedSetOf<String>()
        for (file in files) {
            if (parentOf(file.path) == parent) children.add(file.path)
        }
        for (pending in pendingUploads) {
            if (parentOf(pending) == parent && cacheFile(pending).exists()) {
                children.add(pending)
            }
        }
        for (dir in dirs()) {
            if (parentOf(dir) == parent) children.add(dir)
        }
        val cursor = MatrixCursor(projection ?: DEFAULT_DOCUMENT_PROJECTION)
        for (child in children) addDocumentRow(cursor, child)
        return cursor
    }

    override fun openDocument(
        documentId: String,
        mode: String,
        signal: CancellationSignal?
    ): ParcelFileDescriptor {
        requestRefresh()
        if (documentId == ROOT_DOC_ID || dirs().contains(documentId)) {
            throw FileNotFoundException("pasta não abre como arquivo: $documentId")
        }
        if (!exists(documentId)) {
            throw FileNotFoundException("documento não encontrado: $documentId")
        }
        val cached = cacheFile(documentId)
        val writing = mode.contains("w") || mode.contains("a") || mode.contains("+")
        val truncating = mode == "w" || mode == "wt"
        if (!cached.exists() && !truncating) {
            // Sob demanda: baixa na abertura e fica em cache.
            val config = serverConfig()
                ?: throw FileNotFoundException("Mocambo não configurado no app")
            if (!downloadToCache(config, documentId)) {
                throw FileNotFoundException(
                    "sem cache local e sem rede: $documentId"
                )
            }
        }
        if (truncating) {
            cached.parentFile?.mkdirs()
            cached.writeBytes(ByteArray(0))
        }
        if (!writing) {
            return ParcelFileDescriptor.open(cached, ParcelFileDescriptor.MODE_READ_ONLY)
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            // Sem callback de fechamento: marca pendente e o
            // refresh sobe depois (limitação declarada na spec).
            pendingUploads.add(documentId)
            saveState(null)
            return ParcelFileDescriptor.open(
                cached, ParcelFileDescriptor.parseMode(mode)
            )
        }
        val storageManager =
            context!!.getSystemService(StorageManager::class.java)
        val callback = object : ProxyFileDescriptorCallback() {
            private val raf = RandomAccessFile(cached, "rw")

            override fun onGetSize(): Long = raf.length()

            override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
                raf.seek(offset)
                val read = raf.read(data, 0, size)
                return if (read < 0) 0 else read
            }

            override fun onWrite(offset: Long, size: Int, data: ByteArray): Int {
                raf.seek(offset)
                raf.write(data, 0, size)
                return size
            }

            override fun onFsync() {
                raf.fd.sync()
            }

            override fun onRelease() {
                try {
                    raf.close()
                } catch (_: IOException) {
                }
                pendingUploads.add(documentId)
                saveState(null)
                if (uploadPath(documentId)) {
                    notifyChanged(parentOf(documentId))
                }
            }
        }
        return storageManager.openProxyFileDescriptor(
            ParcelFileDescriptor.parseMode(mode), callback, handler!!
        )
    }

    override fun createDocument(
        parentDocumentId: String,
        mimeType: String,
        displayName: String
    ): String {
        requestRefresh()
        val parent = if (parentDocumentId == ROOT_DOC_ID) "" else parentDocumentId
        if (parent.isNotEmpty() && !dirs().contains(parent)) {
            throw FileNotFoundException("pasta não encontrada: $parentDocumentId")
        }
        val cleanName = displayName.replace("/", "_").trim()
        if (cleanName.isEmpty()) throw IllegalArgumentException("nome vazio")
        var candidate = if (parent.isEmpty()) cleanName else "$parent/$cleanName"
        var suffix = 1
        while (exists(candidate)) {
            val stem = cleanName.substringBeforeLast(".", cleanName)
            val extension = cleanName.substringAfterLast(".", "")
            val unique = if (extension.isEmpty() || extension == cleanName) {
                "$cleanName ($suffix)"
            } else {
                "$stem ($suffix).$extension"
            }
            candidate = if (parent.isEmpty()) unique else "$parent/$unique"
            suffix++
        }
        if (mimeType == DocumentsContract.Document.MIME_TYPE_DIR) {
            localDirs.add(candidate)
            saveState(null)
        } else {
            val cached = cacheFile(candidate)
            cached.parentFile?.mkdirs()
            if (!cached.exists()) cached.writeBytes(ByteArray(0))
            pendingUploads.add(candidate)
            saveState(null)
            executor.execute { uploadPath(candidate) }
        }
        notifyChanged(parent)
        return candidate
    }

    override fun deleteDocument(documentId: String) {
        requestRefresh()
        if (documentId == ROOT_DOC_ID) {
            throw UnsupportedOperationException("a raiz não apaga")
        }
        if (dirs().contains(documentId) && files.none { it.path == documentId }) {
            val prefix = "$documentId/"
            val hasChildren = files.any { it.path.startsWith(prefix) } ||
                localDirs.any { it.startsWith(prefix) }
            if (hasChildren) {
                throw UnsupportedOperationException(
                    "pasta com conteúdo não apaga pelo seletor"
                )
            }
            localDirs.remove(documentId)
            saveState(null)
            notifyChanged(parentOf(documentId))
            return
        }
        if (!exists(documentId)) {
            throw FileNotFoundException("documento não encontrado: $documentId")
        }
        // Apagar no seletor é apagar em todos os dispositivos
        // (tombstone #67): o seletor mostra o depósito.
        val config = serverConfig()
            ?: throw IllegalStateException("Mocambo não configurado no app")
        val (status, _) = try {
            http(
                config, "DELETE",
                "${config.baseUrl}/api/sync/files/${encodePath(documentId)}" +
                    "?confirm=all&device_id=$DEVICE_ID"
            )
        } catch (e: Exception) {
            throw IllegalStateException("sem rede para apagar em todos: ${e.message}")
        }
        if (status !in 200..299 && status != 404) {
            throw IllegalStateException("servidor recusou apagar: HTTP $status")
        }
        cacheFile(documentId).delete()
        pendingUploads.remove(documentId)
        files = files.filter { it.path != documentId }
        saveState(null)
        notifyChanged(parentOf(documentId))
    }

    override fun renameDocument(documentId: String, displayName: String): String {
        requestRefresh()
        if (documentId == ROOT_DOC_ID || dirs().contains(documentId)) {
            throw UnsupportedOperationException(
                "renomear pasta pelo seletor fica para fatia seguinte"
            )
        }
        if (!exists(documentId)) {
            throw FileNotFoundException("documento não encontrado: $documentId")
        }
        val cleanName = displayName.replace("/", "_").trim()
        if (cleanName.isEmpty()) throw IllegalArgumentException("nome vazio")
        val parent = parentOf(documentId)
        val target = if (parent.isEmpty()) cleanName else "$parent/$cleanName"
        if (target == documentId) return documentId
        if (exists(target)) {
            throw IllegalStateException("já existe: $target")
        }
        val cached = cacheFile(documentId)
        if (!cached.exists()) {
            val config = serverConfig()
                ?: throw IllegalStateException("Mocambo não configurado no app")
            if (!downloadToCache(config, documentId)) {
                throw IllegalStateException("sem cache local e sem rede")
            }
        }
        val targetCache = cacheFile(target)
        targetCache.parentFile?.mkdirs()
        cached.copyTo(targetCache, overwrite = true)
        pendingUploads.add(target)
        saveState(null)
        if (!uploadPath(target)) {
            throw IllegalStateException("sem rede para renomear")
        }
        deleteDocument(documentId)
        notifyChanged(parent)
        return target
    }

    override fun getDocumentType(documentId: String): String {
        if (documentId == ROOT_DOC_ID || dirs().contains(documentId)) {
            return DocumentsContract.Document.MIME_TYPE_DIR
        }
        return mimeTypeOf(documentId)
    }

    override fun isChildDocument(parentDocumentId: String, documentId: String): Boolean {
        if (parentDocumentId == ROOT_DOC_ID) return documentId != ROOT_DOC_ID
        return documentId.startsWith("$parentDocumentId/")
    }

}
