param(
    [int]$Port = 8080,
    [switch]$Remove
)

$RuleName = "LAN Audio Cast (TCP $Port)"

# Self-elevate if not running as Administrator
$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)

if (-not $isAdmin) {
    Write-Host "Requesting Administrator privileges to configure Windows Defender Firewall..." -ForegroundColor Yellow
    $argList = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"", "-Port", $Port)
    if ($Remove) { $argList += "-Remove" }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList
    exit 0
}

try {
    $existing = Get-NetFirewallRule -DisplayName $RuleName -ErrorAction SilentlyContinue
    if ($Remove) {
        if ($existing) {
            Remove-NetFirewallRule -DisplayName $RuleName
            Write-Host "Removed firewall rule: $RuleName" -ForegroundColor Green
        } else {
            Write-Host "Firewall rule not found: $RuleName" -ForegroundColor Yellow
        }
    } else {
        if ($existing) {
            Remove-NetFirewallRule -DisplayName $RuleName
        }
        New-NetFirewallRule `
            -DisplayName $RuleName `
            -Direction Inbound `
            -Action Allow `
            -Protocol TCP `
            -LocalPort $Port `
            -Profile Private `
            -Description "Allows phones on your local Private Wi-Fi network to connect to LAN Audio Cast." | Out-Null
        Write-Host "Firewall rule created: $RuleName (Inbound TCP $Port on Private networks)" -ForegroundColor Green
    }
} catch {
    Write-Host "Failed to update Windows Firewall: $_" -ForegroundColor Red
    exit 1
}

Write-Host ""
Read-Host "Press Enter to close"
