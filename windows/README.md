# Mocambo no Windows (para a Lisi)

Drive do Mocambo como unidade mapeada no Windows, com as pastas
fixadas guardadas inteiras no computador (funcionam sem internet)
e o resto sob demanda pela unidade. Decisão e motivos:
`docs/specs/63-drive-windows.md` (WebDAV mapeado agora; WinFsp só
se este caminho mostrar limite no uso real — é o seu teste que
decide).

## Antes de começar

Você precisa de um **token de serviço** do Mocambo com escopo de
escrita, criado para a sua usuária. Quem cria é a Lumen, no
servidor:

```text
mocambo create-service-token --user <sua-usuária> --scope rw
```

O token aparece uma vez só. Ele é a "senha" da unidade mapeada —
trate como senha, não mande por mensagem aberta.

## 1. Mapear a unidade

No PowerShell, na pasta `windows/` deste repositório:

```powershell
.\mapear-mocambo.ps1 -Servidor https://<endereço-do-mocambo> -Usuario <sua-usuária>
```

Ele pede o token sem mostrar na tela e mapeia a unidade `M:`
(persistente: volta ao reiniciar). Para desmapear:
`net use M: /delete`.

Se o PowerShell recusar script ("execução de scripts
desabilitada"), rode uma vez:
`Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`.

## 2. Pastas fixadas offline

Fixar pasta é escolha por dispositivo; para este computador o
dispositivo se chama `windows-lisi`. Com a pasta fixada (a Lumen
fixa pela API, ou depois pela interface), rode:

```powershell
$env:MOCAMBO_TOKEN = "<token>"
.\sincronizar-fixadas.ps1 -Servidor https://<endereço-do-mocambo> -Usuario <sua-usuária>
```

Isso mantém `C:\Users\<você>\MocamboFixadas` com cópia integral
das fixadas: baixa o que falta, sobe o que você editou offline
(com a mesma regra de conflito dos outros aparelhos — se outra
versão mais nova venceu, a sua fica guardada no servidor, nada
some) e apaga a cópia local do que foi apagado em todos os
dispositivos.

Para rodar sozinho (ao entrar no Windows e a cada 30 minutos):

```powershell
.\registrar-tarefa.ps1 -Servidor https://<endereço-do-mocambo> -Usuario <sua-usuária>
```

A tarefa lê o token da variável de ambiente do seu usuário
(`setx MOCAMBO_TOKEN "<token>"` uma vez; fica guardado no seu
perfil do Windows, como outras credenciais suas).

## Limites conhecidos do WebDAV mapeado

- **Arquivo maior que 50 MB** não abre pela unidade (limite
  padrão do Windows). Para liberar: registro
  `HKLM\SYSTEM\CurrentControlSet\Services\WebClient\Parameters`,
  valor `FileSizeLimitInBytes` = `ffffffff` (hex), e reiniciar o
  serviço WebClient. Peça ajuda à Lumen antes de mexer em
  registro, se preferir.
- Pasta com milhares de arquivos pode demorar para listar.
- Trava de arquivo do Office funciona, mas é mais fraca que numa
  pasta local: evite o mesmo documento aberto em dois lugares.
- Sem internet, a unidade `M:` não abre; as pastas fixadas em
  `MocamboFixadas` abrem e editam normalmente, e sincronizam
  depois.

## Teste que fecha o ticket #63

Conta para a Lumen como foi:

1. A unidade mapeou e voltou depois de reiniciar?
2. Abrir e salvar arquivo pequeno e um maior que 50 MB.
3. Documento do Office: abrir, editar, salvar, fechar.
4. Sem internet: editar arquivo da pasta fixada; voltar a
   internet e conferir que subiu.
5. Apagar um arquivo na unidade e conferir que sumiu nos outros
   aparelhos (apagar aqui apaga em todos).

Se algo disso falhar ou ficar lento a ponto de atrapalhar, o
próximo passo é o cliente WinFsp (drive de verdade) — já está
desenhado na spec, só não foi construído sem necessidade provada.
