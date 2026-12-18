<#
.SYNOPSIS
    Read-only live system reconnaissance script for msi_lite (MSI Control).
.DESCRIPTION
    Collects toolchain, hardware, running/installed baseline apps (RAM & normalized CPU%),
    data channels (WMI, Shared Memory, local IPC, config formats), driver/security policy,
    Windows Power Plans, and MSI USB HID devices.
    Strictly read-only. Auto-redacts PII before output for safe use in public docs.
#>
[CmdletBinding()]
param(
    [int]$CpuSampleSeconds = 3
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'SilentlyContinue'

function Protect-Pii {
    param([AllowNull()][string]$Text)
    if ([string]::IsNullOrEmpty($Text)) { return $Text }
    $out = $Text
    if ($env:USERPROFILE)  { $out = $out -replace [regex]::Escape($env:USERPROFILE), '%USERPROFILE%' }
    if ($env:LOCALAPPDATA) { $out = $out -replace [regex]::Escape($env:LOCALAPPDATA), '%LOCALAPPDATA%' }
    if ($env:APPDATA)      { $out = $out -replace [regex]::Escape($env:APPDATA), '%APPDATA%' }
    if ($env:USERNAME)     { $out = $out -replace ("(?<![A-Za-z0-9_-])" + [regex]::Escape($env:USERNAME) + "(?![A-Za-z0-9_-])"), '<USER>' }
    if ($env:COMPUTERNAME) { $out = $out -replace ("(?<![A-Za-z0-9_-])" + [regex]::Escape($env:COMPUTERNAME) + "(?![A-Za-z0-9_-])"), '<HOST>' }
    $out = $out -replace 'S-1-5-21-\d+(?:-\d+)+', '<SID>'
    $out = $out -replace '(?i)\b([0-9A-F]{2}[:-]){5}[0-9A-F]{2}\b', '<REDACTED_MAC>'
    return $out
}

function Write-Section {
    param([string]$Title)
    Write-Output ""
    Write-Output "===================================================================="
    Write-Output " $Title"
    Write-Output "===================================================================="
}

# 1. TOOLCHAIN
Write-Section "1. TOOLCHAIN"
$pwshVer = $PSVersionTable.PSVersion.ToString()
$rustcVer = (rustc --version 2>$null) -join ' '
$cargoVer = (cargo --version 2>$null) -join ' '
$rustTargets = (rustup target list --installed 2>$null) -join ', '
Write-Output "pwsh          : $pwshVer"
Write-Output "rustc         : $rustcVer"
Write-Output "cargo         : $cargoVer"
Write-Output "rust targets  : $rustTargets"

$raPath = "D:\Downloads\rust-anything-v6.1.0-x86_64-pc-windows-msvc\rust-anything-v6.1.0-x86_64-pc-windows-msvc\rust-anything.exe"
if (Test-Path $raPath) {
    $raVer = (& $raPath --version 2>$null) -join ' '
    Write-Output "rust-anything : $raVer"
} else {
    Write-Output "rust-anything : not found at expected path"
}

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (Test-Path $vswhere) {
    $vsJson = & $vswhere -all -products * -format json 2>$null | ConvertFrom-Json
    foreach ($vs in $vsJson) {
        Write-Output "VS Instance   : $($vs.displayName) $($vs.installationVersion) (complete=$($vs.isComplete))"
        Write-Output "VS Path       : $(Protect-Pii $vs.installationPath)"
        $msvcDirs = Get-ChildItem (Join-Path $vs.installationPath "VC\Tools\MSVC") -Directory -ErrorAction SilentlyContinue
        foreach ($m in $msvcDirs) {
            $hasCl = Test-Path (Join-Path $m.FullName "bin\Hostx64\x64\cl.exe")
            $hasLink = Test-Path (Join-Path $m.FullName "bin\Hostx64\x64\link.exe")
            Write-Output "MSVC Toolset  : $($m.Name) (Hostx64\x64 cl=$hasCl link=$hasLink)"
        }
    }
}
$sdkBase = "${env:ProgramFiles(x86)}\Windows Kits\10\Include"
if (Test-Path $sdkBase) {
    $sdks = (Get-ChildItem $sdkBase -Directory | Select-Object -ExpandProperty Name) -join ', '
    Write-Output "Windows SDKs  : $sdks"
}

# 2. HARDWARE
Write-Section "2. HARDWARE"
$bb = Get-CimInstance Win32_BaseBoard | Select-Object -First 1
$bios = Get-CimInstance Win32_BIOS | Select-Object -First 1
$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$cs = Get-CimInstance Win32_ComputerSystem | Select-Object -First 1
$logicalCores = [int]$cpu.NumberOfLogicalProcessors

Write-Output "Mainboard     : $($bb.Manufacturer) | $($bb.Product) | rev $($bb.Version)"
Write-Output "BIOS          : $($bios.Manufacturer) | $($bios.SMBIOSBIOSVersion) | $($bios.ReleaseDate.ToString('yyyy-MM-dd'))"
Write-Output "CPU           : $($cpu.Name) ($($cpu.NumberOfCores)C / $logicalCores T, $($cpu.MaxClockSpeed) MHz base)"
Write-Output "RAM           : $([math]::Round($cs.TotalPhysicalMemory / 1GB, 2)) GB"

$gpus = Get-CimInstance Win32_VideoController
foreach ($g in $gpus) {
    $vram = if ($g.AdapterRAM) { "$([math]::Round($g.AdapterRAM / 1GB, 2)) GB" } else { "virtual/N/A" }
    Write-Output "Display       : $($g.Name) | Driver $($g.DriverVersion) | VRAM $vram"
}

$nvmlPaths = @(
    "C:\Windows\System32\nvml.dll",
    "C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll"
) | Where-Object { Test-Path $_ }
$nvmlStore = Get-ChildItem "C:\Windows\System32\DriverStore\FileRepository" -Filter "nvml.dll" -Recurse -ErrorAction SilentlyContinue |
    Select-Object -ExpandProperty FullName
$allNvml = @($nvmlPaths) + @($nvmlStore) | Select-Object -Unique
foreach ($p in $allNvml) {
    $fi = Get-Item $p
    Write-Output "nvml.dll      : $(Protect-Pii $p) ($($fi.Length) bytes)"
}
$nvSmiOut = nvidia-smi --query-gpu=name,driver_version,temperature.gpu,fan.speed,power.draw --format=csv,noheader 2>$null
if ($nvSmiOut) {
    Write-Output "nvidia-smi    : $nvSmiOut"
}

Write-Output "-- PnP Super I/O / LPC / SMBus / ACPI (read-only) --"
Get-CimInstance Win32_PnPEntity | Where-Object {
    $_.Name -match 'Nuvoton|ITE|Winbond|Fintek|Super|LPC|SMBus|ACPI Fan' -or
    ($_.DeviceID -match 'ACPI\\PNP0C14')
} | Sort-Object DeviceID | ForEach-Object {
    Write-Output ("  {0,-48} | {1}" -f $_.Name, (Protect-Pii $_.DeviceID))
}

# 3. RUNNING & INSTALLED APPS BASELINE
Write-Section "3. RUNNING & INSTALLED APPS BASELINE"
$procRegex = '^(CC_Engine_x64|DCv2|HWMonitor|MSIAfterburner|RTSS|HWiNFO|LibreHardwareMonitor|OpenHardwareMonitor|FanControl|ThrottleStop|MSI\..*|MSI_.*)$'

function Get-RawProcSnapshot {
    $map = @{}
    $rows = Get-CimInstance Win32_PerfRawData_PerfProc_Process | Where-Object { $_.Name -match $procRegex }
    foreach ($r in $rows) {
        $map[[int]$r.IDProcess] = $r
    }
    return $map
}

$snap1 = Get-RawProcSnapshot
Start-Sleep -Seconds $CpuSampleSeconds
$snap2 = Get-RawProcSnapshot

$procByPid = @{}
Get-Process | ForEach-Object { $procByPid[$_.Id] = $_ }

$totalWs = 0.0
$totalPriv = 0.0
$totalPageFile = 0.0
$totalCpuPct = 0.0
$msiWs = 0.0
$msiPriv = 0.0
$msiPageFile = 0.0
$msiCpuPct = 0.0
$msiCount = 0
$count = 0

Write-Output ("Sample window: {0}s, Logical cores: {1}" -f $CpuSampleSeconds, $logicalCores)
Write-Output ("{0,-24} {1,7} {2,9} {3,11} {4,11} {5,11}" -f "Process", "PID", "WS_MB", "PrivWS_MB", "Commit_MB", "NormCPU%")
Write-Output ("-" * 78)

foreach ($procId in ($snap2.Keys | Sort-Object { $snap2[$_].Name })) {
    $r2 = $snap2[$procId]
    $r1 = $snap1[$procId]
    $wsMb = [math]::Round($r2.WorkingSet / 1MB, 2)
    $privWsMb = [math]::Round($r2.WorkingSetPrivate / 1MB, 2)
    $commitMb = [math]::Round($r2.PageFileBytes / 1MB, 2)

    $normCpu = 0.0
    if ($r1 -and ([uint64]$r2.Timestamp_Sys100NS -gt [uint64]$r1.Timestamp_Sys100NS)) {
        $dProc = [double]([uint64]$r2.PercentProcessorTime - [uint64]$r1.PercentProcessorTime)
        $dTime = [double]([uint64]$r2.Timestamp_Sys100NS - [uint64]$r1.Timestamp_Sys100NS)
        if ($dProc -ge 0 -and $dTime -gt 0) {
            $normCpu = [math]::Round(($dProc / $dTime / $logicalCores) * 100.0, 3)
        }
    }

    $totalWs += $wsMb
    $totalPriv += $privWsMb
    $totalPageFile += $commitMb
    $totalCpuPct += $normCpu
    $count++

    if ($r2.Name -ne 'HWMonitor') {
        $msiWs += $wsMb
        $msiPriv += $privWsMb
        $msiPageFile += $commitMb
        $msiCpuPct += $normCpu
        $msiCount++
    }

    Write-Output ("{0,-24} {1,7} {2,9:F2} {3,11:F2} {4,11:F2} {5,11:F3}" -f $r2.Name, $procId, $wsMb, $privWsMb, $commitMb, $normCpu)
}
Write-Output ("-" * 78)
Write-Output ("MSI ONLY ({0} procs){1,11} {2,9:F2} {3,11:F2} {4,11:F2} {5,11:F3}" -f $msiCount, "", $msiWs, $msiPriv, $msiPageFile, $msiCpuPct)
Write-Output ("TOTAL    ({0} procs){1,11} {2,9:F2} {3,11:F2} {4,11:F2} {5,11:F3}" -f $count, "", $totalWs, $totalPriv, $totalPageFile, $totalCpuPct)

Write-Output ""
Write-Output "-- Running Services (MSI / Monitoring / Fan) --"
Get-CimInstance Win32_Service | Where-Object {
    $_.Name -match 'MSI|Central|Case|CC_Engine|HWMonitor|HWiNFO|Afterburner|LibreHardware|FanControl|PawnIO'
} | Sort-Object Name | ForEach-Object {
    Write-Output ("  {0,-22} | {1,-8} | {2,-7} | PID {3,-6} | {4}" -f $_.Name, $_.State, $_.StartMode, $_.ProcessId, (Protect-Pii $_.PathName))
}

Write-Output ""
Write-Output "-- Installed Monitoring / Fan / MSI Software --"
Get-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*",
                 "HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\*",
                 "HKCU:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\*" |
    Where-Object {
        $_.DisplayName -match 'MSI|HWiNFO|HWMonitor|Afterburner|RivaTuner|FanControl|LibreHardware|OpenHardware|ThrottleStop|AIDA64|PawnIO|CPUID' -and
        $_.DisplayName -notmatch 'vs_'
    } | Sort-Object DisplayName | ForEach-Object {
        Write-Output ("  {0,-36} | {1,-16} | {2}" -f $_.DisplayName, $_.DisplayVersion, $_.Publisher)
    }

# 4. DATA CHANNELS
Write-Section "4. DATA CHANNELS (WMI / SHM / IPC / CONFIGS)"
$nsNames = Get-CimInstance -Namespace root -ClassName __NAMESPACE | Select-Object -ExpandProperty Name
foreach ($ns in @('LibreHardwareMonitor', 'OpenHardwareMonitor', 'WMI', 'cimv2')) {
    $exists = $nsNames -contains $ns
    Write-Output ("WMI root\{0,-22} : {1}" -f $ns, $(if ($exists) { 'PRESENT' } else { 'absent' }))
}

$msiWmi = Get-CimClass -Namespace root\WMI | Where-Object {
    $_.CimClassName -match '^(MSI_|Msi_|WMI_MS|ISR_MSI|MSAcpi_ThermalZoneTemperature)'
} | Select-Object -ExpandProperty CimClassName | Sort-Object
Write-Output "root\WMI MSI/Thermal classes : $($msiWmi -join ', ')"
$tz = Get-CimInstance -Namespace root\WMI -ClassName MSAcpi_ThermalZoneTemperature
Write-Output "MSAcpi_ThermalZoneTemperature instances: $(@($tz).Count)"

Write-Output "-- Shared Memory (MemoryMappedFile::OpenExisting read-only) --"
$shmNames = @(
    "Global\HWiNFO_SENS_SM2", "HWiNFO_SENS_SM2",
    "MAHMSharedMemory", "Global\MAHMSharedMemory",
    "RTSSSharedMemoryV2", "Global\RTSSSharedMemoryV2",
    "AIDA64_SensorValues", "Global\AIDA64_SensorValues",
    "GPUZShMem", "CoreTempMappingObject",
    "Global\LibreHardwareMonitor", "Global\OpenHardwareMonitor",
    "Global\MSI_Center_SM", "Global\CC_Engine_SM"
)
foreach ($name in $shmNames) {
    $status = "absent"
    try {
        $mmf = [System.IO.MemoryMappedFiles.MemoryMappedFile]::OpenExisting($name, [System.IO.MemoryMappedFiles.MemoryMappedFileRights]::Read)
        $mmf.Dispose()
        $status = "OPEN (readable)"
    } catch [System.IO.FileNotFoundException] {
        $status = "absent"
    } catch {
        $status = "error: $($_.Exception.GetType().Name)"
    }
    Write-Output ("  {0,-28} : {1}" -f $name, $status)
}

Write-Output "-- Local Listening TCP Ports (MSI/Monitoring) --"
$activePids = @($snap2.Keys)
Get-NetTCPConnection -State Listen | Where-Object { $activePids -contains $_.OwningProcess } |
    Sort-Object LocalPort | ForEach-Object {
        $pname = $snap2[[int]$_.OwningProcess].Name
        Write-Output ("  {0}:{1,-6} | {2} (PID {3})" -f $_.LocalAddress, $_.LocalPort, $pname, $_.OwningProcess)
    }

Write-Output "-- Named Pipes (MSI/Monitoring) --"
[System.IO.Directory]::GetFiles("\\.\pipe\") | Where-Object {
    $_ -match 'msi|cc_engine|central|terminal|dcv2|hwm|fan|mystic'
} | Sort-Object | ForEach-Object {
    Write-Output "  $(Protect-Pii $_)"
}

Write-Output "-- Config / Fan-Curve Locations & Formats --"
$cfgCandidates = @(
    "C:\ProgramData\MSI\MSI Center\DCv2\user.config",
    "C:\Program Files (x86)\MSI\MSI Center\Data\CCE_List.xml",
    "C:\Program Files (x86)\MSI\MSI Center\Data\DuetDefaultProfile.xml",
    "C:\Program Files (x86)\MSI\MSI Center\Lib\CCD_MB.xml",
    "C:\Program Files (x86)\MSI Afterburner\MSIAfterburner.cfg",
    "C:\Program Files (x86)\MSI Afterburner\Profiles\MSIAfterburner.cfg",
    "C:\Program Files (x86)\MSI Afterburner\Profiles\Profile1.cfg",
    "C:\Program Files (x86)\MSI Afterburner\Profiles\VEN_10DE&DEV_2182&SUBSYS_37501462&REV_A1&BUS_1&DEV_0&FN_0.cfg",
    "C:\Program Files\HWiNFO64\HWiNFO64.INI"
)
foreach ($f in $cfgCandidates) {
    if (Test-Path $f) {
        $fi = Get-Item $f
        Write-Output ("  [FILE] {0} ({1} bytes)" -f (Protect-Pii $f), $fi.Length)
    }
}
foreach ($rk in @(
    "HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Setting\FAN1",
    "HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Setting\FAN4",
    "HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Component\User Scenario\User Scenario",
    "HKLM:\SOFTWARE\WOW6432Node\MSI\MSI Center\Component\Engine\CW_Data"
)) {
    if (Test-Path $rk) {
        Write-Output ("  [REG]  {0}" -f (Protect-Pii $rk))
    }
}

# 5. DRIVERS & SECURITY POLICY
Write-Section "5. DRIVERS & SECURITY POLICY"
$drvTargets = @("PawnIO", "WinRing0", "WinRing0_1_2_0", "LibreHardwareMonitor", "OpenHardwareMonitor", "RTCore64", "msisadrv", "NTIOLib", "cpuz165")
foreach ($t in $drvTargets) {
    $drv = Get-CimInstance Win32_SystemDriver | Where-Object { $_.Name -like "*$t*" -or $_.PathName -like "*$t*" }
    if ($drv) {
        foreach ($d in $drv) {
            Write-Output ("  Driver {0,-18} | State={1,-8} | Start={2,-7} | Path={3}" -f $d.Name, $d.State, $d.StartMode, (Protect-Pii $d.PathName))
        }
    } else {
        Write-Output ("  Driver {0,-18} : absent" -f $t)
    }
}
$pawnDir = "C:\Program Files\PawnIO"
Write-Output ("PawnIO folder present         : {0}" -f (Test-Path $pawnDir))

$ciCfg = Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control\CI\Config"
$dg = Get-CimInstance -Namespace root\Microsoft\Windows\DeviceGuard -ClassName Win32_DeviceGuard | Select-Object -First 1
$hvciKey = Test-Path "HKLM:\SYSTEM\CurrentControlSet\Control\DeviceGuard\Scenarios\HypervisorEnforcedCodeIntegrity"
Write-Output "VulnerableDriverBlocklistEnable : $($ciCfg.VulnerableDriverBlocklistEnable)"
Write-Output "VBS Status                      : $($dg.VirtualizationBasedSecurityStatus) (2=Running)"
Write-Output "CodeIntegrityEnforcementStatus  : $($dg.CodeIntegrityPolicyEnforcementStatus) (2=Enforced)"
Write-Output "HVCI Scenario Reg Key Present   : $hvciKey"
Write-Output "DeviceGuard Services Running    : $(($dg.SecurityServicesRunning) -join ', ')"

# 6. POWER PLANS
Write-Section "6. WINDOWS POWER PLANS"
powercfg /list | ForEach-Object { Protect-Pii $_ }

# 7. USB HID (MSI / MYSTIC LIGHT)
Write-Section "7. USB / HID (VID_1462 / VID_0DB0)"
$msiUsb = Get-CimInstance Win32_PnPEntity | Where-Object { $_.DeviceID -match 'VID_1462|VID_0DB0' }
if ($msiUsb) {
    foreach ($u in $msiUsb) {
        Write-Output ("  {0} | {1} | {2}" -f $u.Name, $u.PNPClass, (Protect-Pii $u.DeviceID))
    }
} else {
    Write-Output "None found (0 PnP/USB/HID devices matching VID_1462 or VID_0DB0)"
}
