# Run every workspace test against an isolated, disposable SQL Server fixture.
[CmdletBinding()]
param(
    [string]$Image = 'mcr.microsoft.com/mssql/server:2022-latest',
    [string]$Cargo = 'cargo',
    [string[]]$CargoArguments = @('test', '--workspace', '--no-fail-fast')
)

$ErrorActionPreference = 'Stop'
$fixtureName = 'tablex-test-' + [guid]::NewGuid().ToString('N')
$containerId = $null
$testExitCode = 1
$variables = @('MSSQL_SA_PASSWORD', 'SQLCMDPASSWORD', 'TABLEX_MSSQL_HOST',
    'TABLEX_MSSQL_PORT', 'TABLEX_MSSQL_USER', 'TABLEX_MSSQL_PASSWORD', 'TABLEX_MSSQL_DB')
$previousEnvironment = @{}
foreach ($name in $variables) {
    $previousEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

try {
    # Pass the generated password through the environment, never command text or logs.
    $randomBytes = New-Object byte[] 24
    $random = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try { $random.GetBytes($randomBytes) } finally { $random.Dispose() }
    $env:MSSQL_SA_PASSWORD = 'Tx!9' + ([BitConverter]::ToString($randomBytes) -replace '-', '')
    $env:SQLCMDPASSWORD = $env:MSSQL_SA_PASSWORD

    Write-Host 'Starting an isolated SQL Server fixture on a Docker-assigned localhost port'
    $containerId = (& docker run --detach --rm --name $fixtureName `
        --label tablex.test-fixture=sqlserver `
        --publish '127.0.0.1::1433' --env ACCEPT_EULA=Y --env MSSQL_SA_PASSWORD `
        $Image | Select-Object -Last 1)
    if ($LASTEXITCODE -ne 0 -or $containerId -notmatch '^[a-f0-9]{64}$') {
        throw 'Could not start the SQL Server fixture'
    }

    $binding = & docker port $containerId 1433/tcp
    if ($LASTEXITCODE -ne 0 -or $binding -notmatch '^127\.0\.0\.1:(\d+)$') {
        throw 'Could not determine the fixture port'
    }
    $env:TABLEX_MSSQL_PORT = $Matches[1]
    $env:TABLEX_MSSQL_HOST = '127.0.0.1'
    $env:TABLEX_MSSQL_USER = 'sa'
    $env:TABLEX_MSSQL_PASSWORD = $env:MSSQL_SA_PASSWORD
    $env:TABLEX_MSSQL_DB = 'shop'

    $ready = $false
    $deadline = [DateTime]::UtcNow.AddSeconds(120)
    while ([DateTime]::UtcNow -lt $deadline) {
        & docker exec --env SQLCMDPASSWORD $containerId /opt/mssql-tools18/bin/sqlcmd `
            -S localhost -U sa -C -b -l 2 -Q 'SET NOCOUNT ON; SELECT 1' 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) { $ready = $true; break }
        Start-Sleep -Seconds 2
    }
    if (-not $ready) { throw 'SQL Server fixture did not become ready within 120 seconds' }

    $seedSql = @'
CREATE DATABASE [shop];
GO
USE [shop];
CREATE TABLE dbo.customers (id INT PRIMARY KEY, name NVARCHAR(100) NOT NULL);
INSERT INTO dbo.customers (id, name) VALUES (1, N'Ada'), (2, N'Grace');
GO
'@
    $seedSql | & docker exec --interactive --env SQLCMDPASSWORD $containerId `
        /opt/mssql-tools18/bin/sqlcmd -S localhost -U sa -C -b
    if ($LASTEXITCODE -ne 0) { throw 'Could not seed the SQL Server fixture' }

    Write-Host 'Running Cargo tests against the configured SQL Server fixture'
    Push-Location (Split-Path -Parent $PSScriptRoot)
    try {
        & $Cargo @CargoArguments
        $testExitCode = $LASTEXITCODE
    } finally {
        Pop-Location
    }
} finally {
    if ($containerId -match '^[a-f0-9]{64}$') {
        # Only remove the exact container created by this invocation.
        & docker rm --force $containerId | Out-Null
        if ($LASTEXITCODE -ne 0) { Write-Warning "Could not remove fixture container $fixtureName" }
    }
    foreach ($name in $variables) {
        [Environment]::SetEnvironmentVariable($name, $previousEnvironment[$name], 'Process')
    }
}
exit $testExitCode
