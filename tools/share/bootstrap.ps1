# serialwrap @@VERSION@@ 免安裝分享（issue 414）。由 scripts/rust/share_bootstrap.py 依發行檔產生，請勿手改。
#
# 執行檔只放在目前使用者專屬的工作目錄：不需要管理員權限、不安裝、不建立服務、不改系統設定。
# 下載物全部在記憶體核對 SHA-256，都相符才寫入磁碟；寫入後再由同一個 handle 核對並持有到程式結束，
# 核對與執行之間沒有可被替換的空檔。分享紀錄的處置與補清由 serialwrap share stop 負責，這裡只清自己放的執行檔。
$ErrorActionPreference = 'Stop'

$Bundle = @{ Name = '@@ZIP_NAME@@'; Url = '@@ZIP_URL@@'; Sha256 = '@@ZIP_SHA256@@' }
$Tunnel = @{ Name = '@@PROVIDER_NAME@@'; Url = '@@PROVIDER_URL@@'; Sha256 = '@@PROVIDER_SHA256@@' }
$Files = @(
    @{ Name = 'serialwrap.exe'; Entry = '@@BIN@@/serialwrap.exe'; Sha256 = '@@CLI_SHA256@@' }
    @{ Name = 'serialwrapd.exe'; Entry = '@@BIN@@/serialwrapd.exe'; Sha256 = '@@DAEMON_SHA256@@' }
    @{ Name = 'serialwrap-share.exe'; Entry = '@@BIN@@/serialwrap-share.exe'; Sha256 = '@@HELPER_SHA256@@' }
    @{ Name = 'cloudflared.exe'; Entry = ''; Sha256 = '@@PROVIDER_SHA256@@' }
)
# 執行檔仍被使用時最多等待的秒數。
$Patience = @@PATIENCE@@

#region 平台
$Me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$AclExtensions = 'System.IO.FileSystemAclExtensions' -as [type]
function Assert-Platform {
    if ($env:OS -ne 'Windows_NT' -or -not [Environment]::Is64BitOperatingSystem) { throw '只支援 64 位元 Windows；沒有下載或執行任何東西' }
}
# 與 serialwrap share 使用同一個工作目錄：系統依 SID 記錄的設定檔目錄。環境變數（例如 TEMP）每個視窗可能不同，因此不使用。
function Get-WorkRoot {
    $machine = [Microsoft.Win32.RegistryKey]::OpenBaseKey('LocalMachine', 'Registry64')
    try {
        $key = $machine.OpenSubKey("SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$Me")
        if ($key) { try { $place = [string]$key.GetValue('ProfileImagePath') } finally { $key.Dispose() } }
    }
    finally { $machine.Dispose() }
    if (-not $place) { throw '找不到目前使用者的設定檔目錄；沒有下載或執行任何東西' }
    return [IO.Path]::Combine($place, 'AppData\Local', "serialwrap-share-$Me")
}
# 舊版的工作目錄；只用來停止並清理那時留下的分享。
function Get-OldRoot { return [IO.Path]::Combine([IO.Path]::GetTempPath(), "serialwrap-share-$Me") }
function Assert-PrivateDirectory([string]$Path) {
    $item = New-Object IO.DirectoryInfo $Path
    if ($item.Exists -and -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        if ($AclExtensions) { $security = $AclExtensions::GetAccessControl($item, 'Owner') } else { $security = $item.GetAccessControl('Owner') }
        if ($security.GetOwner([Security.Principal.SecurityIdentifier]).Value -eq $Me) { return }
    }
    throw "$Path 不是目前使用者專屬的真實目錄；沒有執行任何東西"
}
function New-PrivateDirectory([string]$Path) {
    $security = New-Object Security.AccessControl.DirectorySecurity
    $security.SetSecurityDescriptorSddlForm("O:${Me}D:P(A;OICI;FA;;;$Me)(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")
    if ($AclExtensions) { [void]$AclExtensions::Create((New-Object IO.DirectoryInfo $Path), $security) }
    else { [void][IO.Directory]::CreateDirectory($Path, $security) }
}
function New-ProgramFile([string]$Path) { return [IO.File]::Open($Path, 'CreateNew', 'Write', 'None') }
#endregion

# Ctrl+C 之後的 finally 不能再呼叫 cmdlet，以下一律直接用 .NET；stdout 被導向時只寫 stderr，不混進 --json 的輸出。
function Say([string]$Text) {
    if ([Console]::IsOutputRedirected) { [Console]::Error.WriteLine($Text) } else { $Host.UI.WriteLine($Text) }
}
function Get-Digest($Data) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash($Data)).Replace('-', '') } finally { $sha.Dispose() }
}
# 目前目錄已有同名且摘要相符的檔案時直接使用，沒有網路也能執行。
function Get-Verified($Item) {
    $local = [IO.Path]::Combine((Get-Location -PSProvider FileSystem).ProviderPath, $Item.Name)
    if ([IO.File]::Exists($local)) {
        $bytes = [IO.File]::ReadAllBytes($local)
        if ((Get-Digest $bytes) -eq $Item.Sha256) { Say "使用本地的 $($Item.Name)"; return , $bytes }
        Say "本地的 $($Item.Name) SHA-256 不符，改為下載"
    }
    Say "下載 $($Item.Url)"
    $client = New-Object Net.WebClient
    try { $bytes = $client.DownloadData($Item.Url) }
    catch { throw "下載 $($Item.Name) 失敗，沒有執行任何下載物：$($_.Exception.Message)" }
    finally { $client.Dispose() }
    if ((Get-Digest $bytes) -ne $Item.Sha256) { throw "$($Item.Name) 的 SHA-256 不符，沒有執行任何下載物" }
    return , $bytes
}
function Save-Programs([string]$Directory, [byte[]]$ZipBytes, [byte[]]$TunnelBytes) {
    Add-Type -AssemblyName System.IO.Compression
    $zip = New-Object IO.Compression.ZipArchive((New-Object IO.MemoryStream(, $ZipBytes)), [IO.Compression.ZipArchiveMode]::Read)
    try {
        foreach ($file in $Files) {
            if ($file.Entry) { $from = $zip.GetEntry($file.Entry).Open() } else { $from = New-Object IO.MemoryStream(, $TunnelBytes) }
            $to = New-ProgramFile ([IO.Path]::Combine($Directory, $file.Name))
            try { $from.CopyTo($to) } finally { $to.Dispose(); $from.Dispose() }
        }
    }
    finally { $zip.Dispose() }
}
# 以禁止改寫與刪除的方式開啟每個執行檔，並由同一個 handle 核對摘要；回傳的 handle 必須持有到程式結束。
function Open-Programs([string]$Directory) {
    $held = New-Object Collections.ArrayList
    try {
        foreach ($file in $Files) {
            $stream = [IO.File]::Open([IO.Path]::Combine($Directory, $file.Name), 'Open', 'Read', 'Read')
            [void]$held.Add($stream)
            if ((Get-Digest $stream) -ne $file.Sha256) { throw "$($file.Name) 的 SHA-256 不符，沒有執行" }
        }
    }
    catch { Close-All $held; throw }
    return , $held
}
function Close-All($Streams) { foreach ($stream in $Streams) { $stream.Dispose() } }
# 只認工作目錄裡「bundle-<32 位十六進位>」的真實目錄；其他名稱與連結都不是這裡放的。
function Get-Kept([string[]]$Roots) {
    foreach ($root in $Roots) {
        if (-not [IO.Directory]::Exists($root)) { continue }
        foreach ($path in [IO.Directory]::GetDirectories($root, 'bundle-*')) {
            $real = -not ([IO.File]::GetAttributes($path) -band [IO.FileAttributes]::ReparsePoint)
            if ($real -and [IO.Path]::GetFileName($path) -cmatch '^bundle-[0-9a-f]{32}$') { $path }
        }
    }
}
# 先獨占開啟清單內的每個檔案，任一個仍在使用就整包不動並回 $false；清單以外的檔案一律保留。
function Remove-Programs([string]$Directory) {
    if (-not [IO.Directory]::Exists($Directory)) { return $true }
    $held = New-Object Collections.ArrayList
    $paths = New-Object Collections.ArrayList
    try {
        foreach ($file in $Files) {
            $path = [IO.Path]::Combine($Directory, $file.Name)
            if ([IO.File]::Exists($path)) {
                [void]$held.Add([IO.File]::Open($path, 'Open', 'ReadWrite', 'None'))
                [void]$paths.Add($path)
            }
        }
    }
    catch { return $false }
    finally { Close-All $held }
    try {
        foreach ($path in $paths) { [IO.File]::Delete($path) }
        if ([IO.Directory]::GetFileSystemEntries($Directory).Length -eq 0) { [IO.Directory]::Delete($Directory) }
        else { Say "$Directory 有不是這裡放的檔案，保留不刪" }
        return $true
    }
    catch { return $false }
}
# 任一處還有分享記錄：分享仍在執行，或 RX 紀錄尚未處置。只有確定沒有這個檔案才算沒有；看不到時失敗，不得當成已停止。
function Test-Unsettled([string[]]$Roots) {
    foreach ($root in $Roots) {
        try { [void][IO.File]::GetAttributes([IO.Path]::Combine($root, 'journal.json')); return $true }
        catch [IO.FileNotFoundException], [IO.DirectoryNotFoundException] { }
        catch { throw "無法確認 $root 是否還有分享；沒有停止或刪除任何東西：$($_.Exception.Message)" }
    }
    return $false
}
# 依 Windows 的命令列規則加引號，參數原樣送達。
function ConvertTo-Argument([string]$Text) {
    if ($Text -ne '' -and $Text -notmatch '[\s"]') { return $Text }
    return '"' + (($Text -replace '(\\*)"', '$1$1\"') -replace '(\\+)$', '$1$1') + '"'
}
function Invoke-Program([string]$Program, [string[]]$Arguments) {
    $info = New-Object Diagnostics.ProcessStartInfo
    $info.FileName = $Program
    $info.UseShellExecute = $false
    # cd 不會改變 PowerShell 行程本身的工作目錄；相對的 --keep-log 要以使用者看到的目錄為準。
    $info.WorkingDirectory = (Get-Location -PSProvider FileSystem).ProviderPath
    $info.Arguments = (@($Arguments | ForEach-Object { ConvertTo-Argument $_ })) -join ' '
    $process = [Diagnostics.Process]::Start($info)
    # Ctrl+C 會同時送到子程序；一定等它撤權並釋放 COM 後才往下清理。
    try { $process.WaitForExit() } finally { $process.WaitForExit() }
    return $process.ExitCode
}
# 另一個視窗的 share stop 可能還在使用同一份執行檔：等它結束再決定去留。
function Close-Bundle([string[]]$Roots, [string]$Directory) {
    $command = "& '$([IO.Path]::Combine($Directory, 'serialwrap.exe').Replace("'", "''"))' share stop"
    for ($i = 0; $i -le $Patience * 2; $i++) {
        if (Test-Unsettled $Roots) {
            if (-not (Test-InUse $Directory)) {
                Say "分享記錄還沒有處置完，先保留 $Directory。`n處置並清掉：把原來那一行最後的 COM 與選項換成 -Stop 再執行一次（只處置紀錄：$command）"
                return
            }
        }
        elseif (Remove-Programs $Directory) { return }
        if ($i -eq 6) { Say '執行檔仍在使用中（例如另一個視窗的 share stop），等它結束後清理；按 Ctrl+C 可以不等。' }
        [Threading.Thread]::Sleep(500)
    }
    Say "執行檔仍在使用中，先保留 $Directory；之後以 -Stop 再執行一次就會清掉"
}
function Test-InUse([string]$Directory) {
    foreach ($file in $Files) {
        $path = [IO.Path]::Combine($Directory, $file.Name)
        try { if ([IO.File]::Exists($path)) { [IO.File]::Open($path, 'Open', 'ReadWrite', 'None').Dispose() } } catch { return $true }
    }
    return $false
}

Assert-Platform
$words = @(foreach ($word in $args) {
        if ($word -is [array]) { throw '參數不可含逗號分隔的清單；一次只分享一個 COM' }
        [string]$word
    })
$stopping = $words.Count -gt 0 -and $words[0] -eq '-Stop'
if ($stopping) { $command = @('share', 'stop') + @($words | Select-Object -Skip 1) } else { $command = @('share') + $words }

$root = Get-WorkRoot
$places = @($root, (Get-OldRoot))
foreach ($place in $places) { if ([IO.Directory]::Exists($place)) { Assert-PrivateDirectory $place } }
if (-not (Test-Unsettled $places)) {
    # 沒有分享在進行：前一次被強制結束留下的執行檔可以清掉。
    foreach ($path in @(Get-Kept $places)) { if (-not (Remove-Programs $path)) { Say "$path 仍在使用中，保留不動" } }
    if ($stopping) {
        Say '沒有進行中或待處置的分享。'
        $global:LASTEXITCODE = 0
        return
    }
}

$directory = $null
$held = $null
$started = $false
$borrowed = $false
try {
    foreach ($path in @(Get-Kept $places)) {
        # 另一個視窗正在使用的那一份可以共用，但去留由那個視窗決定。
        $borrowed = Test-InUse $path
        try { $held = Open-Programs $path; $directory = $path; break } catch { $held = $null }
    }
    if (-not $held) {
        $borrowed = $false
        $zipBytes = Get-Verified $Bundle
        $tunnelBytes = Get-Verified $Tunnel
        if (-not [IO.Directory]::Exists($root)) { New-PrivateDirectory $root }
        Assert-PrivateDirectory $root
        $directory = [IO.Path]::Combine($root, 'bundle-' + [Guid]::NewGuid().ToString('N'))
        New-PrivateDirectory $directory
        Assert-PrivateDirectory $directory
        Save-Programs $directory $zipBytes $tunnelBytes
        $zipBytes = $tunnelBytes = $null
        $held = Open-Programs $directory
    }
    $started = $true
    $code = Invoke-Program ([IO.Path]::Combine($directory, 'serialwrap.exe')) $command
}
finally {
    if ($held) { Close-All $held }
    if ($started) { if (-not $borrowed) { Close-Bundle $places $directory } }
    elseif ($directory) { [void](Remove-Programs $directory) }
}
if (-not (Test-Unsettled $places)) { foreach ($path in @(Get-Kept $places)) { [void](Remove-Programs $path) } }
$global:LASTEXITCODE = $code
