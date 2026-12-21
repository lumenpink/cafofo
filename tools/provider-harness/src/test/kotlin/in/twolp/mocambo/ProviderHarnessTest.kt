package `in`.twolp.mocambo

import android.content.pm.ProviderInfo
import android.provider.DocumentsContract
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.File
import java.io.FileInputStream
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.ServerSocket
import java.net.URL
import java.security.MessageDigest

/**
 * Exercita o MocamboDocumentsProvider REAL (o mesmo arquivo-fonte
 * do app, copiado no build — ver build.gradle) do jeito que o app
 * de arquivos do Android faz:
 * queryRoots -> queryDocument(raiz) -> queryChildDocuments(raiz)
 * -> queryChildDocuments(pasta) -> openDocument(arquivo).
 *
 * Contrato sob prova (docs/dev/documents-provider.md, #98):
 * consulta responde do snapshot, sem esperar rede; o refresh é
 * assíncrono; a falha do refresh aparece nomeada no resumo da raiz.
 *
 * Propriedades:
 *  - mocambo.baseUrl: servidor Mocambo real (o run.sh sobe antes).
 *  - mocambo.mode: "healthy" (servidor no ar, árvore semeada)
 *    ou "down" (baseUrl morta: consultas não podem bloquear e a
 *    falha tem que aparecer no resumo da raiz).
 */
@RunWith(RobolectricTestRunner::class)
// O manifesto de teste (src/test/AndroidManifest.xml) declara o
// ambiente do app com fidelidade (pacote, provider, authority),
// mas a CRIAÇÃO do provider não depende mais de o Robolectric
// resolver essa declaração: o newProvider monta o ProviderInfo
// no código e o entrega ao create(ProviderInfo) do controlador
// (sexta rodada da prova, tulipa-infra#247 — ver newProvider).
@Config(sdk = [34], manifest = "src/test/AndroidManifest.xml")
class ProviderHarnessTest {

    private fun sha256Hex(bytes: ByteArray): String =
        MessageDigest.getInstance("SHA-256").digest(bytes)
            .joinToString("") { String.format("%02x", it.toInt() and 0xFF) }

    private fun httpGetJson(url: String): JSONObject {
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = 10_000
        conn.readTimeout = 10_000
        val text = conn.inputStream.bufferedReader().readText()
        conn.disconnect()
        return JSONObject(text)
    }

    private fun rows(cursor: android.database.Cursor): List<Map<String, Any?>> {
        val out = mutableListOf<Map<String, Any?>>()
        val cols = cursor.columnNames
        while (cursor.moveToNext()) {
            val row = mutableMapOf<String, Any?>()
            for (i in cols.indices) {
                row[cols[i]] = when (cursor.getType(i)) {
                    android.database.Cursor.FIELD_TYPE_INTEGER -> cursor.getLong(i)
                    android.database.Cursor.FIELD_TYPE_STRING -> cursor.getString(i)
                    else -> null
                }
            }
            out.add(row)
        }
        cursor.close()
        return out
    }

    private fun newProvider(baseUrl: String): MocamboDocumentsProvider {
        val app = RuntimeEnvironment.getApplication()
        val appFlutter = File(app.filesDir.parentFile, "app_flutter")
        appFlutter.mkdirs()
        File(appFlutter, "config.json").writeText(
            JSONObject()
                .put("serverUrl", baseUrl)
                .put("username", "")
                .put("password", "")
                .toString()
        )
        // Criação PROGRAMÁTICA do provider (sexta rodada da prova
        // no obizero, tulipa-infra#247): o ProviderInfo é montado
        // aqui, no código, e entregue ao create(ProviderInfo) do
        // ContentProviderController — a criação NÃO depende de o
        // Robolectric resolver a declaração do manifesto.
        //
        // Por que: o create() sem argumentos (o das cinco
        // primeiras rodadas, via buildContentProvider(...).create())
        // resolve o ProviderInfo pelo PackageManager a partir do
        // manifesto; quando a resolução não acha a declaração, ele
        // registra o erro e segue com null, e o attachInfo do
        // DocumentsProvider estoura NPE ("info is null") — foi o
        // ponto exato de falha das rodadas 4 e 5, com e sem o
        // manifesto de teste presente. Variável removida: o info
        // nasce aqui.
        //
        // Os campos são os que o próprio DocumentsProvider lê no
        // attachInfo (android-all API 34, conferido no bytecode):
        // authority (registerAuthority), exported == true,
        // grantUriPermissions == true e readPermission ==
        // writePermission == MANAGE_DOCUMENTS; fora isso ele
        // lança SecurityException. name, packageName e
        // applicationInfo espelham a declaração real do app, como
        // viriam num ProviderInfo resolvido pelo sistema.
        //
        // Caminho escolhido: create(ProviderInfo), API pública do
        // org.robolectric.android.controller.ContentProviderController
        // na pilha 4.14.1 (shadows-framework 4.14.1; assinaturas
        // conferidas no jar publicado). A alternativa
        // create(String) monta um ProviderInfo só com a authority
        // e cairia nas checagens do attachInfo acima; o create()
        // sem argumentos é justamente o caminho removido.
        val info = ProviderInfo().apply {
            name = MocamboDocumentsProvider::class.java.name
            packageName = "in.twolp.mocambo"
            authority = MocamboDocumentsProvider.AUTHORITY
            applicationInfo = app.applicationInfo
            exported = true
            grantUriPermissions = true
            readPermission = "android.permission.MANAGE_DOCUMENTS"
            writePermission = "android.permission.MANAGE_DOCUMENTS"
        }
        return Robolectric.buildContentProvider(MocamboDocumentsProvider::class.java)
            .create(info).get()
    }

    private fun rootSummary(provider: MocamboDocumentsProvider): String? {
        val roots = rows(provider.queryRoots(null))
        assertEquals("queryRoots deve devolver exatamente 1 raiz", 1, roots.size)
        return roots[0][DocumentsContract.Root.COLUMN_SUMMARY] as? String
    }

    @Test
    fun consultasDoFilesContraOServidorReal() {
        val base = System.getProperty("mocambo.baseUrl")
        assertTrue("mocambo.baseUrl não definida", !base.isNullOrEmpty())

        // Verdade do servidor, lida direto da API que o provedor usa.
        val manifest = httpGetJson("$base/api/sync/manifest?device_id=app")
        val filesArr = manifest.getJSONArray("files")
        assertTrue("servidor sem arquivos semeados", filesArr.length() > 0)
        val expected = filesArr.getJSONObject(0)
        val expectedPath = expected.getString("path")
        val expectedSha = expected.getString("sha256")
        val expectedDir = expectedPath.substringBeforeLast("/", "")
        val expectedName = expectedPath.substringAfterLast("/")

        val provider = newProvider(base)

        // 1. Raízes: o Files lista o Mocambo a partir daqui.
        val roots = rows(provider.queryRoots(null))
        assertEquals("queryRoots deve devolver exatamente 1 raiz", 1, roots.size)
        val rootDocId = roots[0][DocumentsContract.Root.COLUMN_DOCUMENT_ID] as String
        println("RAIZ: ${roots[0]}")

        // 2. O documento da raiz tem que ser uma pasta navegável,
        // respondido do snapshot, sem esperar o refresh.
        val rootDoc = rows(provider.queryDocument(rootDocId, null))
        assertEquals(1, rootDoc.size)
        assertEquals(
            DocumentsContract.Document.MIME_TYPE_DIR,
            rootDoc[0][DocumentsContract.Document.COLUMN_MIME_TYPE]
        )

        // 3. Filhos da raiz: a árvore aparece quando o refresh
        // assíncrono pousa. Sondar como o Files faz ao ser
        // notificado, com prazo — consulta nenhuma espera a rede.
        val deadline = System.currentTimeMillis() + 30_000
        var dirRow: Map<String, Any?>? = null
        var rootChildren: List<Map<String, Any?>> = emptyList()
        while (System.currentTimeMillis() < deadline) {
            // O cast fixa a sobrecarga que o provedor implementa,
            // (String, Array<out String>?, String?); sem ele o null
            // final é ambíguo com a sobrecarga de Bundle.
            rootChildren = rows(provider.queryChildDocuments(rootDocId, null, null as String?))
            dirRow = rootChildren.firstOrNull {
                it[DocumentsContract.Document.COLUMN_DISPLAY_NAME] == expectedDir
            }
            if (dirRow != null) break
            Thread.sleep(500)
        }
        if (dirRow == null) {
            throw AssertionError(
                "pasta '$expectedDir' não apareceu nos filhos da raiz em 30s: $rootChildren"
            )
        }
        println("FILHOS DA RAIZ: $rootChildren")
        assertEquals(
            DocumentsContract.Document.MIME_TYPE_DIR,
            dirRow[DocumentsContract.Document.COLUMN_MIME_TYPE]
        )

        // 4. Filhos da pasta: o arquivo semeado aparece com tipo de arquivo.
        val dirChildren = rows(provider.queryChildDocuments(expectedDir, null, null as String?))
        println("FILHOS DE $expectedDir: $dirChildren")
        val fileRow = dirChildren.firstOrNull {
            it[DocumentsContract.Document.COLUMN_DISPLAY_NAME] == expectedName
        } ?: throw AssertionError(
            "arquivo '$expectedName' não aparece em '$expectedDir': $dirChildren"
        )
        val fileMime = fileRow[DocumentsContract.Document.COLUMN_MIME_TYPE] as String
        assertTrue("mime de arquivo não pode ser pasta", fileMime != DocumentsContract.Document.MIME_TYPE_DIR)

        // 5. Abrir o arquivo pelo provider devolve os bytes do servidor.
        val pfd = provider.openDocument(expectedPath, "r", null)
        val bytes = FileInputStream(pfd.fileDescriptor).use { it.readBytes() }
        pfd.close()
        assertEquals("sha256 do openDocument difere do manifesto", expectedSha, sha256Hex(bytes))
        println("OPEN OK: $expectedPath sha256=$expectedSha")

        // 6. Com o refresh pousado e bom, o resumo da raiz é o normal.
        assertEquals("Depósito Mocambo", rootSummary(provider))
    }

    @Test
    fun consultasComServidorForaDoAr() {
        val base = System.getProperty("mocambo.baseUrl")
        assertTrue("mocambo.baseUrl não definida", !base.isNullOrEmpty())
        if (System.getProperty("mocambo.mode") != "down") {
            println("modo != down: diagnóstico de servidor fora do ar pulado")
            return
        }
        val provider = newProvider(base)
        val roots = rows(provider.queryRoots(null))
        val rootDocId = roots[0][DocumentsContract.Root.COLUMN_DOCUMENT_ID] as String

        // A consulta NÃO pode bloquear a thread do seletor por
        // dezenas de segundos: o Files desiste da raiz muito antes.
        val t0 = System.currentTimeMillis()
        val children = rows(provider.queryChildDocuments(rootDocId, null, null as String?))
        val elapsed = System.currentTimeMillis() - t0
        println("SERVIDOR FORA: queryChildDocuments(raiz) levou ${elapsed}ms, filhos=${children.size}")
        assertTrue(
            "queryChildDocuments bloqueou ${elapsed}ms com o servidor fora do ar",
            elapsed < 5_000
        )

        // E a falha do refresh tem que virar estado visível: o
        // resumo da raiz nomeia o problema, nunca silêncio.
        val deadline = System.currentTimeMillis() + 20_000
        var summary: String? = null
        while (System.currentTimeMillis() < deadline) {
            summary = rootSummary(provider)
            if (summary != null && summary.startsWith("Sem conexão com o servidor")) break
            Thread.sleep(500)
        }
        println("SERVIDOR FORA: resumo da raiz = $summary")
        assertTrue(
            "resumo da raiz devia nomear a falha do refresh; foi: $summary",
            summary != null && summary.startsWith("Sem conexão com o servidor")
        )
    }

    @Test
    fun consultasComServidorLentoNaoBloqueiam() {
        // Servidor lento de mentira, dentro do próprio teste: aceita
        // a conexão e não responde. O refresh pode apodrecer na
        // thread dele até o timeout; a consulta, não.
        val serverSocket = ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))
        val stub = Thread {
            try {
                val socket = serverSocket.accept()
                Thread.sleep(120_000)
                socket.close()
            } catch (_: Exception) {
                // Soquete fechado no fim do teste: acabou a lentidão.
            }
        }
        stub.isDaemon = true
        stub.start()
        try {
            val provider = newProvider("http://127.0.0.1:${serverSocket.localPort}")
            val roots = rows(provider.queryRoots(null))
            val rootDocId = roots[0][DocumentsContract.Root.COLUMN_DOCUMENT_ID] as String
            val t0 = System.currentTimeMillis()
            rows(provider.queryDocument(rootDocId, null))
            rows(provider.queryChildDocuments(rootDocId, null, null as String?))
            val elapsed = System.currentTimeMillis() - t0
            println("SERVIDOR LENTO: queryDocument+queryChildDocuments(raiz) levaram ${elapsed}ms")
            assertTrue(
                "consultas bloquearam ${elapsed}ms com o servidor lento",
                elapsed < 5_000
            )
        } finally {
            serverSocket.close()
        }
    }
}
