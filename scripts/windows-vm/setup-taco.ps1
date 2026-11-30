# First-logon setup of the Taco Windows test VM. Runs once, as the local administrator.
# @TACO_PUBKEY@ is replaced by scripts/windows-vm-setup.sh when the config ISO is built.
$ErrorActionPreference = 'Continue'
Start-Transcript -Path C:\taco-setup.log -Force

# Guest tools and drivers from the virtio-win ISO (any drive letter).
foreach ($d in 'D','E','F','G','H') {
    $msi = $d + ':\virtio-win-gt-x64.msi'
    if (Test-Path $msi) {
        Start-Process msiexec.exe -ArgumentList "/i `"$msi`" /qn /norestart" -Wait
        break
    }
}

# Never sleep, never lock, so the display always shows the desktop.
powercfg /change monitor-timeout-ac 0
powercfg /change standby-timeout-ac 0
powercfg /change hibernate-timeout-ac 0
New-Item -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' -Force | Out-Null
Set-ItemProperty -Path 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' -Name NoLockScreen -Value 1 -Type DWord
Set-ItemProperty -Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' -Name InactivityTimeoutSecs -Value 0 -Type DWord
Set-ItemProperty -Path 'HKCU:\Control Panel\Desktop' -Name ScreenSaveActive -Value 0

# OpenSSH Server (a Windows capability, fetched from Windows Update through the VM's network).
for ($i = 0; $i -lt 10; $i++) {
    try {
        Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 -ErrorAction Stop | Out-Null
        break
    } catch {
        Write-Host "OpenSSH capability attempt $i failed: $_"
        Start-Sleep -Seconds 20
    }
}
Set-Service -Name sshd -StartupType Automatic
New-ItemProperty -Path 'HKLM:\SOFTWARE\OpenSSH' -Name DefaultShell -Value 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe' -PropertyType String -Force | Out-Null
$key = '@TACO_PUBKEY@'
$file = 'C:\ProgramData\ssh\administrators_authorized_keys'
New-Item -ItemType Directory -Path 'C:\ProgramData\ssh' -Force | Out-Null
Set-Content -Path $file -Value $key -Encoding ascii
icacls.exe $file /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null
# The rule created by the capability is limited to the Private profile, and the VM's network is Public.
Get-NetConnectionProfile | Set-NetConnectionProfile -NetworkCategory Private
if (Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue) {
    Set-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -Profile Any -Enabled True
} else {
    New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' -Enabled True -Direction Inbound -Protocol TCP -Action Allow -LocalPort 22 -Profile Any | Out-Null
}
Start-Service sshd

# Work directory for the test builds.
New-Item -ItemType Directory -Path C:\taco -Force | Out-Null

Set-Content -Path C:\taco-setup-done.txt -Value (Get-Date -Format o)
Stop-Transcript
