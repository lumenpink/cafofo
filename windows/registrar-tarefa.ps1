# Agenda a sincronizacao das pastas fixadas (#63): ao entrar no
# Windows e a cada 30 minutos. O token vem da variavel de
# ambiente do usuario (setx CAFOFO_TOKEN "<token rw>").
# Uso: .\registrar-tarefa.ps1 -Servidor https://... -Usuario lisi
param(
    [Parameter(Mandatory = $true)][string]$Servidor,
    [Parameter(Mandatory = $true)][string]$Usuario
)

$ErrorActionPreference = "Stop"
$script = Join-Path $PSScriptRoot "sincronizar-fixadas.ps1"

if ([string]::IsNullOrEmpty($env:CAFOFO_TOKEN)) {
    Write-Warning "CAFOFO_TOKEN nao definido neste usuario. Rode antes: setx CAFOFO_TOKEN `"<token rw>`""
}

$acao = New-ScheduledTaskAction -Execute "powershell.exe" -Argument `
    "-NoProfile -ExecutionPolicy RemoteSigned -File `"$script`" -Servidor $Servidor -Usuario $Usuario"
$aoEntrar = New-ScheduledTaskTrigger -AtLogOn
$periodico = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(5) `
    -RepetitionInterval (New-TimeSpan -Minutes 30)
$configuracao = New-ScheduledTaskSettingsSet -StartWhenAvailable `
    -DontStopOnIdleEnd -ExecutionTimeLimit (New-TimeSpan -Hours 2)

Register-ScheduledTask -TaskName "Cafofo - pastas fixadas" `
    -Action $acao -Trigger $aoEntrar, $periodico `
    -Settings $configuracao -Force | Out-Null

Write-Host "Tarefa 'Cafofo - pastas fixadas' registrada (logon + 30 min)."
Write-Host "Remover: Unregister-ScheduledTask -TaskName 'Cafofo - pastas fixadas'"
