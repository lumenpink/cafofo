# DocumentsProvider Android: consulta do snapshot, refresh assíncrono

Documento permanente do contrato do provedor de documentos do app
(`mobile/android/app/src/main/kotlin/in/twolp/mocambo/MocamboDocumentsProvider.kt`),
o que faz o Mocambo aparecer no app de arquivos do Android e no
seletor padrão (SAF). Nasceu do bug #98: o provedor **estava** no
build e registrado, mas tocar no Mocambo dentro do Files abria a
interface do app em vez de navegar pelas pastas ali dentro.

## O defeito (provado na investigação do #98)

Toda operação que o app de arquivos faz — `queryDocument`,
`queryChildDocuments`, `openDocument`, `createDocument`,
`deleteDocument`, `renameDocument` — chamava `refresh(false)` de
forma **síncrona, na thread da consulta**, e o refresh faz HTTP
bloqueante (`connectTimeout` de 10 s + `readTimeout` de 60 s)
dentro de `synchronized(lock)`:

- Com o servidor lento, dormindo ou fora da rede do momento
  (servidor em casa, tablet em outra rede), cada consulta podia
  travar por até ~70 s, e consultas concorrentes serializavam
  atrás da mesma trava. O app de arquivos desiste de provedor que
  não responde: a raiz aparece morta/vazia e o único caminho que
  sobra pra usuária é o ícone do app — o sintoma do #98.
- Se a busca do manifesto falhava, a falha era **engolida em
  silêncio** (`catch (_: Exception) { return }`): árvore vazia
  para sempre, sem sinal em lugar nenhum.

Manifesto, registro e contrato com o servidor foram conferidos e
estão íntegros (investigação no #98): o defeito é esse desenho de
refresh no caminho da consulta, não a declaração do provedor.

## O contrato

1. **Consulta nunca espera rede.** `queryRoots`, `queryDocument`,
   `queryChildDocuments` e `openDocument` respondem **na hora, do
   snapshot local** (manifesto persistido em `state.json` + cache
   em disco). Nenhum HTTP bloqueante roda na thread de uma
   consulta, nunca. Abrir arquivo que já está em cache é imediato;
   baixar sob demanda continua sendo da abertura de arquivo ainda
   não cacheado, que é a semântica do `openDocument`, não da
   consulta.
2. **Refresh é assíncrono e fora do caminho da consulta.** As
   operações só **disparam** `requestRefresh()`: com TTL de 30 s e
   voo único (um refresh por vez), ele roda no executor do
   provedor. Quando um manifesto novo pousa, `notifyChange` acorda
   o app de arquivos, que consulta de novo e enxerga a árvore
   atualizada — é assim que o dado fresco aparece sem bloquear
   ninguém.
3. **Falha de refresh é estado visível, nunca silêncio.** A última
   falha fica nomeada (`lastRefreshError`) e vira o **resumo da
   raiz**: `Sem conexão com o servidor (<detalhe>)`, com o detalhe
   da causa (HTTP do servidor ou a exceção de rede). Refresh bom
   limpa o erro. Sem configuração, a raiz mantém o resumo próprio
   ("Configure o servidor no app Mocambo"). Árvore vazia sem
   explicação é reprovação.
4. **Escrita mantém a semântica e a falha explícita.**
   `createDocument`, `deleteDocument` e `renameDocument` seguem as
   regras do #60 (conflito) e do #67 (tombstone): operam sobre o
   snapshot e o cache, sobem pendência pelo executor e, quando a
   operação em si exige rede (apagar em todos, renomear), a falta
   de rede é exceção nomeada — nunca falha engolida. Elas também
   só disparam o refresh assíncrono, sem refresh síncrono.

## Prova

O provedor é exercitado de verdade pelo harness Robolectric
versionado em `tools/provider-harness/` (um comando:
`tools/provider-harness/run.sh`), que compila o
`MocamboDocumentsProvider.kt` **real** do app — nada de cópia —
e o chama do jeito que o app de arquivos chama, contra um
servidor Mocambo local real:

- **Servidor no ar, espaço semeado:** `queryRoots` →
  `queryDocument` da raiz → `queryChildDocuments` até o arquivo
  semeado (a árvore aparece quando o refresh assíncrono pousa, por
  sondagem com prazo, como o Files faz ao ser notificado) →
  `openDocument` com sha256 idêntico ao do manifesto.
- **Servidor fora do ar:** as consultas respondem em menos de 5 s
  e, com a falha do refresh registrada, o resumo da raiz nomeia o
  problema.
- **Servidor lento** (aceita a conexão e não responde): as
  consultas respondem em menos de 5 s do snapshot; o bloqueio fica
  confinado à thread do refresh, onde o timeout mora.

O harness precisa de JVM com TCP de verdade (JDK 17). Na máquina
da Blau o TCP originado por processo JVM é interceptado e
descartado pela plataforma (evidência nos comentários do #98), então
a prova oficial roda no **obizero, via AGY**, até a plataforma
liberar; o aceite em aparelho real é da Lumen. O que roda em
qualquer máquina, inclusive na CI, é o contrato no fonte:
`tests/documents_provider_contract_test.rs`.
