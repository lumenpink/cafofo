# Mapeia o Cafofo como unidade do Windows via WebDAV (#63).
# A "senha" é o token de serviço rw: o WebClient do Windows só
# fala Basic, e o servidor aceita token como senha Basic.
# Uso: .\mapear-cafofo.ps1 -Servidor https://... -Usuario lisi
param(
    [Parameter(Mandatory = $true)][string]$Servidor,
    [Parameter(Mandatory = $true)][string]$Usuario,
    [string]$Letra = "M"
)

$ErrorActionPreference = "Stop"
$Servidor = $Servidor.TrimEnd("/")

$tokenSeguro = Read-Host "Token de servico rw do Cafofo" -AsSecureString
$ponteiro = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($tokenSeguro)
try {
    $token = [Runtime.InteropServices.Marshal]::PtrToStringAuto($ponteiro)
} finally {
    [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($ponteiro)
}

# Remove mapeamento anterior da mesma letra, se houver.
cmd /c "net use ${Letra}: /delete /y" 2>$null | Out-Null

net use "${Letra}:" "$Servidor/dav" $token "/user:$Usuario" /persistent:yes
if ($LASTEXITCODE -ne 0) {
    Write-Error "Falhou ao mapear ${Letra}: - confira endereco, usuaria e token (escopo rw)."
    exit 1
}
Write-Host "Cafofo mapeado em ${Letra}: ($Servidor/dav), persistente."
Write-Host "Desmapear: net use ${Letra}: /delete"
