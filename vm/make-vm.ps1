# Creates a Hyper-V VM for testing Ferro on a clean Windows 11.
# Run it as administrator, after Hyper-V has been turned on and the PC restarted.
param(
    [Parameter(Mandatory)] [string] $Iso,
    [string] $Folder = 'E:\FerroVM',
    [string] $Name = 'Ferro test',
    [int] $MemoryGB = 4,
    # How long to wait for enough free memory before giving up on starting the VM.
    [int] $WaitMinutes = 15
)
$ErrorActionPreference = 'Stop'
$me = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Run this as administrator.' }
if (-not (Test-Path $Iso)) { throw "ISO not found: $Iso" }
if (Get-VM -Name $Name -ErrorAction SilentlyContinue) { throw "A VM named '$Name' already exists." }
New-Item -ItemType Directory -Force $Folder | Out-Null
$vm = @{
    Name = $Name; Generation = 2; Path = $Folder; SwitchName = 'Default Switch'
    MemoryStartupBytes = $MemoryGB * 1GB
    NewVHDPath = "$Folder\disk.vhdx"; NewVHDSizeBytes = 64GB   # grows as needed
}
New-VM @vm | Out-Null
Set-VM -Name $Name -ProcessorCount 4 -StaticMemory -AutomaticCheckpointsEnabled $false
# Windows 11 insists on a TPM.
Set-VMKeyProtector -VMName $Name -NewLocalKeyProtector
Enable-VMTPM -VMName $Name
# Lets files be copied in with Copy-VMFile. Found by id, since its name depends on the Windows language.
Get-VMIntegrationService -VMName $Name |
    Where-Object Id -like '*6C09BB55-D683-4DA0-8931-C9BF705F6480' |
    Enable-VMIntegrationService
$dvd = Add-VMDvdDrive -VMName $Name -Path $Iso -Passthru
Set-VMFirmware -VMName $Name -FirstBootDevice $dvd
'VM created.'
# Starting without enough free memory would fail, or push everything else out to disk.
$need = $MemoryGB + 0.7
$until = (Get-Date).AddMinutes($WaitMinutes)
while (($free = (Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1MB) -lt $need) {
    if ((Get-Date) -gt $until) {
        throw ("Not started: {0:N1} GB of memory is free and {1:N1} GB is needed. Close some apps, then run: Start-VM '{2}'" -f $free, $need, $Name)
    }
    Start-Sleep -Seconds 3
}
Start-VM -Name $Name
vmconnect.exe localhost $Name
'VM started. Click into its window and press a key when it says "Press any key to boot from CD or DVD".'
