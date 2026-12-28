param(
    [int]$Port = 8080,
    [int]$DiscoveryPort = 48291,
    [int]$UdpAudioPort = 48292,
    [switch]$Remove,
    [switch]$NoPause
)

$TcpRuleName = "LAN Audio Cast (TCP $Port)"
$UdpRuleName = "LAN Audio Cast (UDP $DiscoveryPort,$UdpAudioPort)"
$LegacyRuleNames = @(
    $TcpRuleName,
    $UdpRuleName,
    "LAN Audio Cast TCP $Port",
    "LAN Audio Cast UDP"
)

# Self-elevate if not running as Administrator
$isAdmin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator
)

if (-not $isAdmin) {
    Write-Host "Requesting Administrator privileges to configure Windows Defender Firewall..." -ForegroundColor Yellow
    $argList = @(
        "-NoProfile",
        "-ExecutionPolicy", "Bypass",
        "-File", "`"$PSCommandPath`"",
        "-Port", $Port,
        "-DiscoveryPort", $DiscoveryPort,
        "-UdpAudioPort", $UdpAudioPort
    )
    if ($Remove) { $argList += "-Remove" }
    if ($NoPause) { $argList += "-NoPause" }
    Start-Process powershell.exe -Verb RunAs -ArgumentList $argList
    exit 0
}

try {
    $removedAny = $false
    foreach ($name in $LegacyRuleNames) {
        $existing = Get-NetFirewallRule -DisplayName $name -ErrorAction SilentlyContinue
        if ($existing) {
            Remove-NetFirewallRule -DisplayName $name
            $removedAny = $true
        }
    }

    if ($Remove) {
        if ($removedAny) {
            Write-Host "Removed LAN Audio Cast TCP & UDP firewall rules." -ForegroundColor Green
        } else {
            Write-Host "No LAN Audio Cast firewall rules found." -ForegroundColor Yellow
        }
    } else {
        New-NetFirewallRule `
            -DisplayName $TcpRuleName `
            -Direction Inbound `
            -Action Allow `
            -Protocol TCP `
            -LocalPort $Port `
            -Profile Private `
            -Description "Allows phones on your local Private Wi-Fi network to stream audio and sync clocks via LAN Audio Cast." | Out-Null

        New-NetFirewallRule `
            -DisplayName $UdpRuleName `
            -Direction Inbound `
            -Action Allow `
            -Protocol UDP `
            -LocalPort @("$DiscoveryPort", "$UdpAudioPort") `
            -Profile Private `
            -Description "Allows LAN Audio Cast Wi-Fi auto-discovery ($DiscoveryPort) and 5ms UDP low-latency audio ($UdpAudioPort) on Private networks." | Out-Null

        Write-Host "Firewall rules created on Private networks:" -ForegroundColor Green
        Write-Host "  - $TcpRuleName (Inbound TCP $Port)" -ForegroundColor Green
        Write-Host "  - $UdpRuleName (Inbound UDP $DiscoveryPort, $UdpAudioPort)" -ForegroundColor Green
    }
} catch {
    Write-Host "Failed to update Windows Firewall: $_" -ForegroundColor Red
    exit 1
}

if (-not $NoPause) {
    Write-Host ""
    Read-Host "Press Enter to close"
}
