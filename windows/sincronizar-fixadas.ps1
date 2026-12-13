# Cache integral das pastas fixadas no Windows (#63, sobre #59):
# baixa o que falta/divergiu, sobe edicao local pela adjudicacao
# do servidor (#60) e aplica tombstone (#67). O resto continua
# sob demanda pela unidade mapeada.
# Uso: $env:MOCAMBO_TOKEN = "<token rw>"
#      .\sincronizar-fixadas.ps1 -Servidor https://... -Usuario lisi
param(
    [Parameter(Mandatory = $true)][string]$Servidor,
    [Parameter(Mandatory = $true)][string]$Usuario,
    [string]$PastaLocal = (Join-Path $env:USERPROFILE "MocamboFixadas"),
    [string]$DeviceId = "windows-lisi"
)

$ErrorActionPreference = "Stop"
$Servidor = $Servidor.TrimEnd("/")

$token = $env:MOCAMBO_TOKEN
if ([string]::IsNullOrEmpty($token)) {
    $tokenSeguro = Read-Host "Token de servico rw do Mocambo" -AsSecureString
    $ponteiro = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($tokenSeguro)
    try {
        $token = [Runtime.InteropServices.Marshal]::PtrToStringAuto($ponteiro)
    } finally {
        [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($ponteiro)
    }
}

$basico = [Convert]::ToBase64String(
    [Text.Encoding]::UTF8.GetBytes("${Usuario}:${token}"))
$cabecalhos = @{ Authorization = "Basic $basico" }

function Codificar-Caminho([string]$Caminho) {
    ($Caminho -split "/" | ForEach-Object { [uri]::EscapeDataString($_) }) -join "/"
}

function Hash-Local([string]$Arquivo) {
    (Get-FileHash -Algorithm SHA256 -Path $Arquivo).Hash.ToLower()
}

if (-not (Test-Path $PastaLocal)) {
    New-Item -ItemType Directory -Path $PastaLocal | Out-Null
}
$arquivoEstado = Join-Path $PastaLocal ".mocambo-estado.json"
$estado = @{}
if (Test-Path $arquivoEstado) {
    $lido = Get-Content $arquivoEstado -Raw | ConvertFrom-Json
    foreach ($prop in $lido.PSObject.Properties) {
        $estado[$prop.Name] = $prop.Value
    }
}

$manifesto = Invoke-RestMethod -UseBasicParsing -Headers $cabecalhos `
    -Uri "$Servidor/api/sync/manifest?device_id=$DeviceId"

# Tombstones (#67): apagado em todos some daqui tambem, sem
# ressuscitar por upload pendente.
$apagados = @()
foreach ($tombstone in @($manifesto.tombstones)) {
    $local = Join-Path $PastaLocal ($tombstone.path -replace "/", "\")
    if (Test-Path $local) { Remove-Item $local -Force }
    $estado.Remove($tombstone.path)
    $apagados += $tombstone.path
}
if ($apagados.Count -gt 0) {
    $corpo = @{ device_id = $DeviceId; paths = $apagados } | ConvertTo-Json
    Invoke-RestMethod -UseBasicParsing -Method Post -Headers $cabecalhos `
        -ContentType "application/json" -Body $corpo `
        -Uri "$Servidor/api/sync/tombstones/ack" | Out-Null
}

function Baixar([string]$Caminho, [string]$Destino) {
    $pasta = Split-Path $Destino -Parent
    if (-not (Test-Path $pasta)) {
        New-Item -ItemType Directory -Path $pasta -Force | Out-Null
    }
    Invoke-WebRequest -UseBasicParsing -Headers $cabecalhos `
        -Uri "$Servidor/dav/$(Codificar-Caminho $Caminho)" `
        -OutFile $Destino | Out-Null
}

function Subir([string]$Caminho, [string]$Origem, [string]$Base) {
    $declarado = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $extras = @{
        "x-mocambo-declared-mtime" = "$declarado"
        "x-mocambo-device-id"      = $DeviceId
    }
    if (-not [string]::IsNullOrEmpty($Base)) {
        $extras["x-mocambo-base-sha256"] = $Base
    }
    $todos = $cabecalhos.Clone()
    foreach ($chave in $extras.Keys) { $todos[$chave] = $extras[$chave] }
    try {
        $resposta = Invoke-RestMethod -UseBasicParsing -Method Put `
            -Headers $todos -InFile $Origem `
            -Uri "$Servidor/api/sync/files/$(Codificar-Caminho $Caminho)"
        return $resposta
    } catch {
        $status = $_.Exception.Response.StatusCode.value__
        if ($status -eq 409) {
            # Perdeu para versao mais nova: a vencedora volta para
            # ca, a perdedora fica guardada no servidor (#60).
            Write-Host "Conflito em ${Caminho}: versao mais nova do servidor venceu; a sua ficou guardada la."
            Baixar $Caminho $Origem
            return @{ outcome = "lost"; sha256 = (Hash-Local $Origem) }
        }
        if ($status -eq 410) {
            Write-Host "${Caminho} foi apagado em todos os dispositivos; removendo a copia local."
            Remove-Item $Origem -Force
            return @{ outcome = "tombstoned"; sha256 = $null }
        }
        throw
    }
}

$fixadas = @($manifesto.files | Where-Object { $_.pinned })
$conhecidos = @{}
foreach ($arquivo in $fixadas) {
    $conhecidos[$arquivo.path] = $true
    $local = Join-Path $PastaLocal ($arquivo.path -replace "/", "\")
    $base = $estado[$arquivo.path]
    if (Test-Path $local) {
        $hashLocal = Hash-Local $local
        if ($hashLocal -eq $arquivo.sha256) {
            $estado[$arquivo.path] = $arquivo.sha256
            continue
        }
        if (-not [string]::IsNullOrEmpty($base) -and $hashLocal -ne $base) {
            # Editou local desde a ultima sincronizacao: sobe com
            # a base conhecida e o servidor adjudica.
            $resultado = Subir $arquivo.path $local $base
            if ($resultado.sha256) { $estado[$arquivo.path] = $resultado.sha256 }
            else { $estado.Remove($arquivo.path) }
            continue
        }
    }
    Baixar $arquivo.path $local
    $estado[$arquivo.path] = $arquivo.sha256
}

# Arquivo novo dentro de pasta fixada, criado offline: sobe.
foreach ($pasta in @($manifesto.pinned)) {
    $pastaLocalFixada = Join-Path $PastaLocal ($pasta -replace "/", "\")
    if (-not (Test-Path $pastaLocalFixada)) { continue }
    Get-ChildItem $pastaLocalFixada -Recurse -File | ForEach-Object {
        $relativo = $_.FullName.Substring($PastaLocal.Length).TrimStart("\") -replace "\\", "/"
        if ($conhecidos.ContainsKey($relativo)) { return }
        if ($relativo -eq ".mocambo-estado.json") { return }
        $resultado = Subir $relativo $_.FullName $estado[$relativo]
        if ($resultado.sha256) { $estado[$relativo] = $resultado.sha256 }
    }
}

$estado | ConvertTo-Json | Set-Content -Path $arquivoEstado -Encoding UTF8
Write-Host "Pastas fixadas sincronizadas em $PastaLocal ($($fixadas.Count) arquivos)."
