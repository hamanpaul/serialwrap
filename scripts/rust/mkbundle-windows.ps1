#requires -Version 5.1
<#
.SYNOPSIS
  建立 serialwrap Windows x86_64 正式 bundle（OD-78）。與 win-blackbox.ps1 的 dev bundle 完全分離。

.DESCRIPTION
  產出 <Out>\ 目錄（目錄名請用 serialwrap-<VERSION>-windows-x86_64，zip 的頂層即此名）：
    bin\serialwrap.exe、bin\serialwrapd.exe、bin\current-release.json
    versions\<V>\bin\*.exe、versions\<V>\py\（CPython 3.12.3 embeddable＋PyYAML/pyserial＋sw_core）、
    versions\<V>\THIRD-PARTY-LICENSES.txt、versions\<V>\release-manifest.json、versions\<V>\SHA256SUMS
  - -Stage 3（Python daemon 退役）：沒有 versions\<V>\py\，不下載 CPython、不裝 wheel；skill 與 profiles 放在 versions\<V>\assets\。
    com0com 選用元件、分享端與符號檔和 Stage 2 相同。
  - runtime 為 python.org CPython 3.12.3 embeddable（SHA-256 見 win-python-3.12.3.sha256）；
    python312._pth 只含相對路徑（可搬移），sw_core 位於 py\sw_core（Rust install_layout 固定讀此處）。
  - 依賴以 win-bundle-requirements.txt 的 --require-hashes 安裝 wheel。
  - versions\<V>\bin 另含分享端 serialwrap-share.exe（issue 414）；它使用的 cloudflared 只在 manifest 登記固定版本與摘要，
    不隨安裝包散布。
  - 正式發佈可選擇夾帶 com0com 元件；不含 test-fakes、不簽署。
  - 程式碼指紋比照 mkbundle.sh：cargo 期間改寫 crates\sw-cli\src\embedded_code_fingerprint.bin，結束或失敗都還原。
  - 執行檔一律剝除符號（v053 S3，MinGW objcopy）：除錯資訊另存成 <SymbolsOut>\<名稱>.exe.debug 與 SYMBOLS.json，
    不放進 bundle；Stage 2、3 的指紋取剝除後的 serialwrapd.exe。PE 沒有 build-id：剝除後的執行檔以 .gnu_debuglink
    記錄 .debug 的檔名與 CRC32（內在配對），SYMBOLS.json 另記兩者的 SHA-256。

.PARAMETER Out
  輸出 bundle 根目錄（非空且無 .mkbundle-owner 者拒絕覆寫）。
.PARAMETER Stage
  1＝Python daemon；2＝Rust daemon＋Python runtime；3＝Python daemon 退役形狀。
  <SourceRoot>\packaging\python_daemon_retirement.json 的 retired 為 true 時只能建 3。
.PARAMETER SourceRoot
  原始碼根目錄（預設為本腳本所在 repo）。
.PARAMETER PrebuiltBinDir
  已編好的 serialwrap.exe／serialwrapd.exe 目錄（略過 cargo；必須已蓋章程式碼指紋，腳本會以 --version 核對）。
  執行檔必須已剝除符號，並以 objcopy --add-gnu-debuglink 指向同目錄、同一次建置的 <名稱>.exe.debug
  （.gnu_debuglink 記錄檔名與 CRC32）；缺 .gnu_debuglink 或 CRC32 不符即拒收，不會依複製進來的檔案重新認證配對。
  除錯符號檔也會掃描路徑：預編檔須以 --remap-path-prefix 改寫工作樹與 target 路徑後建置，否則拒收。
  僅供無法在本機編譯時使用；release workflow 不使用。
.PARAMETER Com0comZip
  com0com 3.0.0.0 上游簽章 zip；提供時驗證來源雜湊並夾帶選用元件。
.PARAMETER SevenZip
  7z.exe 路徑；省略時先查 PATH，再查 Program Files\7-Zip。
.PARAMETER Com0comFixture
  僅供測試：略過上游 zip 雜湊驗證。
.PARAMETER HostPython
  建置機 Python 3.12（跑 pip 與 manifest schema 驗證；需有 jsonschema）。
.PARAMETER PythonEmbedArchive
  已下載的 python-3.12.3-embed-amd64.zip（仍驗 SHA-256）；未給則從 python.org 下載。
.PARAMETER GitRevision / ContractRevision
  無 .git 的原始碼樹（例如 git archive 解出）時明確指定；有 .git 時省略。
.PARAMETER AllowDirty
  略過乾淨工作樹檢查（僅開發試建）。
.PARAMETER ZipPath
  指定則於驗證後輸出 zip。
.PARAMETER SymbolsOut
  剝除出的符號目錄（<名稱>.exe.debug＋SYMBOLS.json），預設 <Out>-debug；不得位於 Out 之內。
  非空且無 .mkbundle-owner 者拒絕覆寫。發布時目錄名請用 serialwrap-<VERSION>-windows-x86_64-debug（zip 頂層即此名）。
.PARAMETER SymbolsZipPath
  指定則把符號目錄另外輸出成 zip（獨立發布資產，不含 .mkbundle-owner）。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Out,
    [ValidateSet(1, 2, 3)][int]$Stage = 1,
    [string]$SourceRoot,
    [string]$PrebuiltBinDir,
    [string]$Com0comZip,
    [string]$SevenZip,
    [switch]$Com0comFixture,
    [string]$HostPython = 'python',
    [string]$PythonEmbedArchive,
    [string]$GitRevision,
    [string]$ContractRevision,
    [switch]$AllowDirty,
    [string]$ZipPath,
    [string]$SymbolsOut,
    [string]$SymbolsZipPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$OwnerMarker = '.mkbundle-owner'
$ScriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$ToolsRoot = (Resolve-Path (Join-Path $ScriptRoot '..\..')).Path
if (-not $SourceRoot) { $SourceRoot = $ToolsRoot }
$SourceRoot = (Resolve-Path -LiteralPath $SourceRoot).Path

function Fail([string]$Message) { throw "mkbundle-windows.ps1: $Message" }

function Invoke-Native([string]$Exe, [string[]]$Arguments, [string]$What) {
    # 以陣列參數呼叫外部程式並檢查 exit code；回傳 stdout 的字串陣列。
    $output = & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { Fail "$What 失敗 (exit $LASTEXITCODE)：$Exe $($Arguments -join ' ')" }
    return $output
}

function Get-Sha256([string]$Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

if ($Com0comFixture -and -not $Com0comZip) { Fail '-Com0comFixture 必須與 -Com0comZip 一起使用' }
if ($Com0comZip -and -not (Test-Path -LiteralPath $Com0comZip -PathType Leaf)) {
    Fail "找不到 com0com 上游 zip：$Com0comZip"
}

# ---- 版本與來源檢查 ----
$Version = (Get-Content -LiteralPath (Join-Path $SourceRoot 'VERSION') -Raw).Trim()
if ($Version -notmatch '^\d+\.\d+\.\d+$') { Fail "VERSION 格式不合法：$Version" }
$cargoToml = Get-Content -LiteralPath (Join-Path $SourceRoot 'Cargo.toml') -Raw
if ($cargoToml -notmatch '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { Fail 'Cargo.toml 找不到 [workspace.package] version' }
if ($Matches[1] -ne $Version) { Fail "Cargo.toml version $($Matches[1]) 與 VERSION $Version 不一致" }

if (-not $GitRevision -or -not $ContractRevision) {
    if (-not (Test-Path -LiteralPath (Join-Path $SourceRoot '.git'))) {
        Fail '來源沒有 .git，請以 -GitRevision 與 -ContractRevision 明確指定'
    }
    $GitRevision = ([string](Invoke-Native git @('-C', $SourceRoot, 'rev-parse', 'HEAD') 'git rev-parse HEAD')).Trim()
    $ContractRevision = ([string](Invoke-Native git @('-C', $SourceRoot, 'rev-parse', 'HEAD:contracts') 'git rev-parse HEAD:contracts')).Trim()
    if (-not $AllowDirty) {
        $dirty = Invoke-Native git @('-C', $SourceRoot, 'status', '--porcelain', '--untracked-files=all') 'git status'
        if ($dirty) { Fail "正式 bundle 需乾淨工作樹：`n$($dirty -join "`n")" }
    }
}
if ($GitRevision -notmatch '^[0-9a-f]{40}$' -or $ContractRevision -notmatch '^[0-9a-f]{40}$') { Fail 'git revision 格式不合法' }

# 原始碼必須與 Linux 位元組一致（LF）；autocrlf 會讓 sw_core 與資產帶 CRLF。
foreach ($file in Get-ChildItem -LiteralPath (Join-Path $SourceRoot 'sw_core') -Recurse -File -Include *.py, *.md, *.yaml, *.yml |
        Where-Object { $_.FullName -notmatch '__pycache__' }) {
    $bytes = [System.IO.File]::ReadAllBytes($file.FullName)
    if ([Array]::IndexOf($bytes, [byte]13) -ge 0) { Fail "$($file.FullName) 含 CR；請以 core.autocrlf=false 取出原始碼" }
}

# ---- 退役 metadata 守門：與 mkbundle.sh 同一張 bundle_plan 規則表，早於任何刪除、寫入與 cargo ----
Invoke-Native $HostPython @('-I', '-B', (Join-Path $ScriptRoot 'release_assets.py'), 'check-bundle-stage',
    '--source-root', $SourceRoot, '--stage', "$Stage") '退役 metadata 守門' | Out-Host

# ---- 路徑關係與所有權前置檢查（G2：所有檢查都在任何刪除或寫入之前完成）----
$Helper = Join-Path $ScriptRoot 'mkbundle_windows.py'
$Out = [System.IO.Path]::GetFullPath($Out)
if (-not $SymbolsOut) { $SymbolsOut = "$Out-debug" }
$SymbolsOut = [System.IO.Path]::GetFullPath($SymbolsOut)
if ($ZipPath) { $ZipPath = [System.IO.Path]::GetFullPath($ZipPath) }
if ($SymbolsZipPath) { $SymbolsZipPath = [System.IO.Path]::GetFullPath($SymbolsZipPath) }
$pathCheckArgs = @(
    '-I', '-B', $Helper, 'check-paths',
    '--out', $Out,
    '--symbols-out', $SymbolsOut,
    '--source-root', $SourceRoot
)
if ($PrebuiltBinDir) { $pathCheckArgs += @('--prebuilt-bin-dir', [System.IO.Path]::GetFullPath($PrebuiltBinDir)) }
if ($Com0comZip) { $pathCheckArgs += @('--com0com-zip', [System.IO.Path]::GetFullPath($Com0comZip)) }
if ($PythonEmbedArchive) { $pathCheckArgs += @('--python-embed-archive', [System.IO.Path]::GetFullPath($PythonEmbedArchive)) }
if ($ZipPath) { $pathCheckArgs += @('--zip-path', $ZipPath) }
if ($SymbolsZipPath) { $pathCheckArgs += @('--symbols-zip-path', $SymbolsZipPath) }
Invoke-Native $HostPython $pathCheckArgs '輸出路徑與所有權檢查' | Out-Host

# ---- 輸出與符號目錄初始化（前置檢查全數通過後才清空既有目錄）----
if (Test-Path -LiteralPath $Out) {
    $existing = @(Get-ChildItem -LiteralPath $Out -Force)
    if ($existing.Count -gt 0) {
        if (-not (Test-Path -LiteralPath (Join-Path $Out $OwnerMarker))) { Fail "輸出目錄非空且不是 mkbundle 建立：$Out" }
        $existing | Remove-Item -Recurse -Force
    }
}
$null = New-Item -ItemType Directory -Path $Out -Force
Set-Content -LiteralPath (Join-Path $Out $OwnerMarker) -Value 'mkbundle-windows.ps1 建立的輸出目錄' -Encoding UTF8

if (Test-Path -LiteralPath $SymbolsOut) {
    $existing = @(Get-ChildItem -LiteralPath $SymbolsOut -Force)
    if ($existing.Count -gt 0) {
        if (-not (Test-Path -LiteralPath (Join-Path $SymbolsOut $OwnerMarker))) { Fail "符號目錄非空且不是 mkbundle 建立：$SymbolsOut" }
        $existing | Remove-Item -Recurse -Force
    }
}
$null = New-Item -ItemType Directory -Path $SymbolsOut -Force
Set-Content -LiteralPath (Join-Path $SymbolsOut $OwnerMarker) -Value 'mkbundle-windows.ps1 建立的符號目錄' -Encoding UTF8
# 剝除後的執行檔與 .debug 先放在符號目錄下的暫存子目錄，寫出 SYMBOLS.json 前移除。
$SymbolStage = Join-Path $SymbolsOut 'stage.tmp'
$null = New-Item -ItemType Directory -Path $SymbolStage -Force

$VersionDir = Join-Path $Out "versions\$Version"
$VBin = Join-Path $VersionDir 'bin'
$RootBin = Join-Path $Out 'bin'
$null = New-Item -ItemType Directory -Path $VBin, $RootBin -Force

# 以下整段只屬於隨包的 Python runtime；退役包（Stage 3）沒有它。
if ($Stage -ne 3) {
    # ---- CPython 3.12.3 embeddable ----
    $PyDir = Join-Path $VersionDir 'py'
    $null = New-Item -ItemType Directory -Path $PyDir -Force
    $checksumFile = Join-Path $ScriptRoot 'win-python-3.12.3.sha256'
    $expectedZipSha = ((Get-Content -LiteralPath $checksumFile -Raw).Trim() -split '\s+')[0].ToLowerInvariant()
    $archiveName = 'python-3.12.3-embed-amd64.zip'
    $work = Join-Path ([System.IO.Path]::GetTempPath()) ("sw-winbundle-" + [Guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $work -Force
    try {
        $archive = Join-Path $work $archiveName
        if ($PythonEmbedArchive) {
            Copy-Item -LiteralPath $PythonEmbedArchive -Destination $archive -Force
        } else {
            # PowerShell 6 起一律 basic parsing，參數只在 Windows PowerShell 5.1 才有作用。
            $download = @{ Uri = "https://www.python.org/ftp/python/3.12.3/$archiveName"; OutFile = $archive }
            if ($PSVersionTable.PSVersion.Major -lt 6) { $download.UseBasicParsing = $true }
            Invoke-WebRequest @download
        }
        if ((Get-Sha256 $archive) -ne $expectedZipSha) { Fail "CPython embeddable SHA-256 不符（預期 $expectedZipSha）" }
        Expand-Archive -LiteralPath $archive -DestinationPath $PyDir -Force
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
    $PyExe = Join-Path $PyDir 'python.exe'
    if (-not (Test-Path -LiteralPath $PyExe)) { Fail 'embeddable 解壓後找不到 python.exe' }

    # python312._pth 只用相對路徑：`.`＝py\（sw_core、serialwrapd.py 所在），Lib\site-packages＝依賴。
    # 有 ._pth 時 -I／PYTHONPATH 都不影響 sys.path，故 bundle 搬到哪裡都載入同一份。
    $pthFile = Get-ChildItem -LiteralPath $PyDir -Filter 'python*._pth' | Select-Object -First 1
    if (-not $pthFile) { Fail 'embeddable 缺少 python*._pth' }
    $stdlibZip = ($pthFile.BaseName -replace '_pth$', '') + '.zip'
    [System.IO.File]::WriteAllText($pthFile.FullName, ("$stdlibZip`n.`nLib\site-packages`n"), [System.Text.UTF8Encoding]::new($false))
    $SitePackages = Join-Path $PyDir 'Lib\site-packages'
    $null = New-Item -ItemType Directory -Path $SitePackages -Force

    # ---- 依賴（雜湊釘死的 cp312 win_amd64 wheel）----
    Invoke-Native $HostPython @('-m', 'pip', 'install', '--disable-pip-version-check', '--no-deps', '--no-compile',
        '--only-binary=:all:', '--require-hashes', '--platform', 'win_amd64', '--python-version', '3.12',
        '--implementation', 'cp', '--abi', 'cp312', '--target', $SitePackages,
        '-r', (Join-Path $ScriptRoot 'win-bundle-requirements.txt')) 'pip install' | Out-Host

    # ---- sw_core、daemon 入口、VERSION ----
    $copyArgs = @('/E', '/NFL', '/NDL', '/NJH', '/NJS', '/NP', '/XD', '__pycache__', '/XF', '*.pyc')
    & robocopy (Join-Path $SourceRoot 'sw_core') (Join-Path $PyDir 'sw_core') @copyArgs | Out-Null
    if ($LASTEXITCODE -ge 8) { Fail "robocopy sw_core 失敗 (exit $LASTEXITCODE)" }
    Copy-Item -LiteralPath (Join-Path $SourceRoot 'serialwrapd.py') -Destination (Join-Path $PyDir 'serialwrapd.py') -Force
    [System.IO.File]::WriteAllText((Join-Path $PyDir 'VERSION'), "$Version`n", [System.Text.UTF8Encoding]::new($false))
    $reparse = Get-ChildItem -LiteralPath $PyDir -Recurse -Force | Where-Object { $_.Attributes -band [IO.FileAttributes]::ReparsePoint }
    if ($reparse) { Fail "py 內含 symlink／junction：$($reparse[0].FullName)" }

    # ---- runtime 隔離檢查：依賴與 sw_core 都必須由 bundle 載入 ----
    Invoke-Native $PyExe @('-I', '-B', $Helper, 'isolation', '--py-dir', $PyDir) 'runtime 隔離檢查' | Out-Host
} else {
    # ---- 退役包資產：Rust 端固定讀 versions\<V>\assets\ ----
    Invoke-Native $HostPython @('-I', '-B', $Helper, 'retired-assets', '--version-dir', $VersionDir, '--source-root', $SourceRoot) '退役包資產' | Out-Host
}

$Com0comDirectory = $null
if ($Com0comZip) {
    $sevenZipPath = $SevenZip
    if (-not $sevenZipPath) {
        $sevenZipCommand = Get-Command '7z.exe' -ErrorAction SilentlyContinue
        if (-not $sevenZipCommand) { $sevenZipCommand = Get-Command '7z' -ErrorAction SilentlyContinue }
        if ($sevenZipCommand) {
            $sevenZipPath = $sevenZipCommand.Source
        } else {
            $sevenZipPath = Join-Path $env:ProgramFiles '7-Zip\7z.exe'
        }
    }
    if (-not (Test-Path -LiteralPath $sevenZipPath -PathType Leaf)) { Fail "找不到 7z.exe：$sevenZipPath" }
    $sevenZipPath = (Resolve-Path -LiteralPath $sevenZipPath).Path
    $Com0comDirectory = Join-Path $VersionDir 'optional\com0com'
    $null = New-Item -ItemType Directory -Path $Com0comDirectory -Force
    $extractArgs = @(
        '-I', '-B', (Join-Path $ScriptRoot 'extract_com0com.py'),
        $Com0comZip, $Com0comDirectory,
        '--provenance', (Join-Path $SourceRoot 'packaging\com0com\PROVENANCE.json'),
        '--seven-zip', $sevenZipPath
    )
    if ($Com0comFixture) { $extractArgs += '--fixture' }
    Invoke-Native $HostPython $extractArgs 'com0com 上游雜湊驗證與 payload 抽取' | Out-Host
    $com0comPackaging = Join-Path $SourceRoot 'packaging\com0com'
    foreach ($file in 'LICENSE-GPLv2.txt', 'SOURCE.md', 'PROVENANCE.json') {
        Copy-Item -LiteralPath (Join-Path $com0comPackaging $file) -Destination (Join-Path $Com0comDirectory $file) -Force
    }
}

# ---- 程式碼指紋與 Rust 二進位 ----
$fingerprint = $null
if ($Stage -eq 1) {
    $fingerprint = ([string](Invoke-Native $PyExe @('-I', '-B', $Helper, 'fingerprint', '--version-dir', $VersionDir) 'fingerprint' | Select-Object -Last 1)).Trim()
}

$releaseBinaries = @('serialwrap.exe', 'serialwrapd.exe', 'serialwrap-share.exe')
if ($Com0comZip) { $releaseBinaries += 'sw-com0com-helper.exe' }
$builtDir = $null
$Objcopy = $null
if (-not $PrebuiltBinDir) {
    foreach ($candidate in 'x86_64-w64-mingw32-objcopy', 'objcopy') {
        $command = Get-Command $candidate -ErrorAction SilentlyContinue
        if ($command) { $Objcopy = $command.Source; break }
    }
    if (-not $Objcopy) { Fail '找不到 MinGW objcopy（x86_64-w64-mingw32-objcopy 或 objcopy）；剝除並另存符號需要 binutils' }
}

# 剝除 $builtDir\<名稱> 的符號：除錯資訊另存成 $SymbolStage\<名稱>.debug，剝除後的執行檔寫到 $SymbolStage\<名稱>
# 並以 .gnu_debuglink 指回 .debug（檔名＋CRC32）。cargo 產物原地不動。PE 沒有 build-id，同一次建置由 .gnu_debuglink
# 證明；SYMBOLS.json 的 SHA-256 是依當下檔案寫出的，不能單獨當作配對證明。
# validate 只看得到剝除後的 bundle；剝除前先以共用檢查器掃 cargo 原檔（含符號表與除錯字串），測試鉤子檢查不因剝除而變弱。
function Split-ReleaseSymbols([string]$Name) {
    $source = Join-Path $builtDir $Name
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { Fail "找不到 $source" }
    Invoke-Native $HostPython @('-I', '-B', (Join-Path $ScriptRoot 'check_test_hook_markers.py'), '--binary', $source) "測試鉤子檢查（剝除前）$Name" | Out-Host
    Invoke-Native $Objcopy @('--only-keep-debug', $source, (Join-Path $SymbolStage "$Name.debug")) "objcopy --only-keep-debug $Name" | Out-Host
    $stripped = Join-Path $SymbolStage "$Name.stripped"
    Invoke-Native $Objcopy @('--strip-all', $source, $stripped) "objcopy --strip-all $Name" | Out-Host
    Invoke-Native $Objcopy @("--add-gnu-debuglink=$(Join-Path $SymbolStage "$Name.debug")", $stripped, (Join-Path $SymbolStage $Name)) "objcopy --add-gnu-debuglink $Name" | Out-Host
    Remove-Item -LiteralPath $stripped -Force
}

$targetRoot = $null  # 預編路徑沒有 target 目錄；StrictMode 下後面的連結設定核對不能引用未定義的變數
if (-not $PrebuiltBinDir) {
    $stampFile = Join-Path $SourceRoot 'crates\sw-cli\src\embedded_code_fingerprint.bin'
    $placeholder = 'SWFP1:000000000000'
    $targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $SourceRoot 'target' }
    # 相對路徑相對工作樹解讀（cargo 的工作目錄就是工作樹）；去掉結尾的分隔符號，核對與 remap 才不因寫法不同而漏接。
    if (-not [System.IO.Path]::IsPathRooted($targetRoot)) { $targetRoot = Join-Path $SourceRoot $targetRoot }
    $targetRoot = $targetRoot.TrimEnd('\', '/')
    try {
        Push-Location $SourceRoot
        try {
            $env:SW_BUNDLE_VERSION = $Version
            # v053 R8：除錯資訊（DW_AT_comp_dir、行號表）會寫入絕對路徑，不同目錄建出的位元組就不同（V053-16bb798-1）。
            # 每個 cargo build 都把工作樹換成 /workspace、target 目錄換成 /target。
            # - 設定鍵是 target.<host>.rustflags（不是 build.rustflags，後者的優先序較低）；值用 TOML 的單引號字串，Windows 路徑的反斜線才不被當成跳脫字元。
            # - 工作樹在前、target 目錄在後：target 目錄在工作樹之內時，rustc 取最後符合的那條。
            # - 路徑含單引號時無法放進 TOML 單引號字串，直接停止，不默默略過 remap。
            $hostLine = Invoke-Native rustc @('-vV') 'rustc -vV' | Where-Object { $_ -match '^host:' } | Select-Object -First 1
            $hostTriple = ([string]$hostLine -replace '^host:\s*', '').Trim()
            if (-not $hostTriple) { Fail 'rustc -vV 沒有 host 行，無法決定 remap 設定的 target 鍵' }
            if ($SourceRoot.Contains("'") -or $targetRoot.Contains("'")) { Fail "路徑含單引號，無法放進 remap 設定（--remap-path-prefix）：$SourceRoot；$targetRoot" }
            $remapConfig = @('--config', "target.${hostTriple}.rustflags=['--remap-path-prefix=${SourceRoot}=/workspace','--remap-path-prefix=${targetRoot}=/target']")
            # 不帶 --features test-fakes；與 rust.yml 相同 gnu host toolchain（由 RUSTUP_TOOLCHAIN 指定）。
            # v053 R3：daemon（lazy DFA＋字面前置過濾＋PikeVM）與 CLI（只留 PikeVM）一律各自呼叫 cargo；cargo 會合併同一次建置的 feature，
            # 合併建置會讓 CLI 跟著帶上 lazy DFA。引擎標記在放進 bundle 之前由 check_regex_engine.py 核對。
            & cargo build --release --locked @remapConfig -p sw-daemon
            if ($LASTEXITCODE -ne 0) { Fail "Rust daemon cargo build 失敗 (exit $LASTEXITCODE)" }
            $builtDir = Join-Path $targetRoot 'release'
            if ($Stage -ge 2) {
                # 指紋取剝除後、實際放進 bundle 的 daemon：剝除必須在計算指紋之前。
                Split-ReleaseSymbols 'serialwrapd.exe'
                $fingerprint = (Get-Sha256 (Join-Path $SymbolStage 'serialwrapd.exe')).Substring(0, 12)
            }
            if ($fingerprint -notmatch '^[0-9a-f]{12}$') { Fail "程式碼指紋格式不符：$fingerprint" }
            [System.IO.File]::WriteAllText($stampFile, "SWFP1:$fingerprint", [System.Text.UTF8Encoding]::new($false))
            $releasePackages = @('-p', 'sw-cli')
            if ($Com0comZip) { $releasePackages += @('-p', 'sw-com0com-helper') }
            & cargo build --release --locked @remapConfig @releasePackages
            if ($LASTEXITCODE -ne 0) { Fail "cargo build 失敗 (exit $LASTEXITCODE)" }
            # 分享端（issue 414）：TLS／WebSocket 只在這支執行檔，同樣獨立建置，不與主 CLI 合併 feature。
            & cargo build --release --locked @remapConfig -p sw-share --bin serialwrap-share
            if ($LASTEXITCODE -ne 0) { Fail "分享端 cargo build 失敗 (exit $LASTEXITCODE)" }
        } finally {
            Pop-Location
        }
    } finally {
        [System.IO.File]::WriteAllText($stampFile, $placeholder, [System.Text.UTF8Encoding]::new($false))
    }
    if (-not $builtDir) { $builtDir = Join-Path $targetRoot 'release' }
    Split-ReleaseSymbols 'serialwrap.exe'
    if ($Stage -eq 1) { Split-ReleaseSymbols 'serialwrapd.exe' }
    Split-ReleaseSymbols 'serialwrap-share.exe'
    if ($Com0comZip) { Split-ReleaseSymbols 'sw-com0com-helper.exe' }
} else {
    # 預編執行檔必須已剝除並以 .gnu_debuglink 指向同一次建置的 <名稱>.debug；write-manifest 之後的驗證核對
    # 殘留、格式與 .gnu_debuglink 的 CRC32，錯配在 validate／zip 之前就失敗。
    # 這條路徑拿不到剝除前的原檔，validate 的測試鉤子檢查只涵蓋剝除後的執行檔；呼叫端須自行對原檔跑 check_test_hook_markers.py。
    $builtDir = (Resolve-Path -LiteralPath $PrebuiltBinDir).Path
    foreach ($name in $releaseBinaries) {
        foreach ($file in $name, "$name.debug") {
            $source = Join-Path $builtDir $file
            if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { Fail "PrebuiltBinDir 缺少 $file" }
            Copy-Item -LiteralPath $source -Destination (Join-Path $SymbolStage $file) -Force
        }
    }
    if ($Stage -ge 2) {
        $fingerprint = (Get-Sha256 (Join-Path $SymbolStage 'serialwrapd.exe')).Substring(0, 12)
    }
}
if ($fingerprint -notmatch '^[0-9a-f]{12}$') { Fail "程式碼指紋格式不符：$fingerprint" }

# ---- 第三方授權清單（v053 M7）：與這次連結的套件不符就停止；預編執行檔的主機可能沒有 cargo，只核對 Cargo.lock 摘要 ----
$licenseArgs = @('-I', '-B', (Join-Path $ScriptRoot 'third_party_licenses.py'), '--repo', $SourceRoot, 'check', '--platform', 'windows')
if ($PrebuiltBinDir) { $licenseArgs += '--lock-only' }
Invoke-Native $HostPython $licenseArgs '第三方授權清單' | Out-Host
Copy-Item -LiteralPath (Join-Path $SourceRoot 'packaging\third-party\THIRD-PARTY-LICENSES-windows.txt') `
    -Destination (Join-Path $VersionDir 'THIRD-PARTY-LICENSES.txt') -Force

# ---- regex 引擎核對（v053 R2／R3）：daemon 必須是 lazy DFA＋字面前置過濾＋PikeVM、CLI 只能是 PikeVM；核對實際放進 bundle 的（剝除後）執行檔，----
# ---- 預編路徑一樣（引擎被合併或標記不符就在組裝之前中止）。 ----
Invoke-Native $HostPython @('-I', '-B', (Join-Path $ScriptRoot 'check_regex_engine.py'),
    '--binary', (Join-Path $SymbolStage 'serialwrap.exe'), '--binary', (Join-Path $SymbolStage 'serialwrapd.exe')) 'regex 引擎核對' | Out-Host

# ---- 連結設定核對（v053 R7／R8）：建置路徑（工作樹、target 目錄）不得外洩到放進 bundle 的（剝除後）執行檔，否則不同目錄建出的位元組不同；----
# ---- ELF 專用的檢查（符號版本、RELR、unwind）只在 Linux。預編路徑沒有 target 目錄，只核對工作樹。 ----
$forbidPaths = @($SourceRoot, ($SourceRoot -replace '\\', '/'))
if ($targetRoot) { $forbidPaths += @($targetRoot, ($targetRoot -replace '\\', '/')) }
$linkArgs = @('-I', '-B', (Join-Path $ScriptRoot 'check_link_profile.py'), '--platform', 'windows')
foreach ($path in $forbidPaths) { $linkArgs += @('--forbid-path', $path) }
$linkArgs += @('--binary', (Join-Path $SymbolStage 'serialwrap.exe'), '--binary', (Join-Path $SymbolStage 'serialwrapd.exe'))
$linkArgs += @('--binary', (Join-Path $SymbolStage 'serialwrap-share.exe'), '--debug-file', (Join-Path $SymbolStage 'serialwrap-share.exe.debug'))
# 路徑只會留在分離的除錯符號檔（DW_AT_comp_dir、行號表）：.debug 也要核對，否則不可重現的建置會過關。
$linkArgs += @('--debug-file', (Join-Path $SymbolStage 'serialwrap.exe.debug'), '--debug-file', (Join-Path $SymbolStage 'serialwrapd.exe.debug'))
Invoke-Native $HostPython $linkArgs '連結設定核對' | Out-Host

foreach ($name in 'serialwrap.exe', 'serialwrapd.exe') {
    if (-not (Test-Path -LiteralPath (Join-Path $SymbolStage $name))) { Fail "找不到 $SymbolStage\$name" }
    Copy-Item -LiteralPath (Join-Path $SymbolStage $name) -Destination (Join-Path $VBin $name) -Force
    Copy-Item -LiteralPath (Join-Path $SymbolStage $name) -Destination (Join-Path $RootBin $name) -Force
}

# 分享端只放版本根；安裝根 bin\ 的 serialwrap.exe 會到同版本的 versions\<V>\bin 找它。
Copy-Item -LiteralPath (Join-Path $SymbolStage 'serialwrap-share.exe') -Destination (Join-Path $VBin 'serialwrap-share.exe') -Force

$Com0comHelper = $null
if ($Com0comZip) {
    $helperSource = Join-Path $SymbolStage 'sw-com0com-helper.exe'
    if (-not (Test-Path -LiteralPath $helperSource -PathType Leaf)) {
        Fail "找不到 com0com helper：$helperSource"
    }
    $Com0comHelper = Join-Path $VBin 'sw-com0com-helper.exe'
    Copy-Item -LiteralPath $helperSource -Destination $Com0comHelper -Force
}

# ---- 符號目錄：版本根 bin\ 每個執行檔的 .debug 與 SYMBOLS.json（v053 S3）----
# 版本根 bin\ 至此已定案；配對在跑執行檔、validate 與 zip 之前核對，錯配（含 -PrebuiltBinDir 帶進來的）不會先產出 zip。
foreach ($exe in Get-ChildItem -LiteralPath $VBin -File) {
    $debug = Join-Path $SymbolStage "$($exe.Name).debug"
    if (-not (Test-Path -LiteralPath $debug -PathType Leaf)) { Fail "缺少 $($exe.Name) 的符號檔" }
    Copy-Item -LiteralPath $debug -Destination (Join-Path $SymbolsOut "$($exe.Name).debug") -Force
}
Remove-Item -LiteralPath $SymbolStage -Recurse -Force
# write-manifest 寫出 SYMBOLS.json 後立即核對雜湊、格式、殘留、檔案集合與 .gnu_debuglink；配對方式固定為 sha256。
$symbolArgs = @('-I', '-B', (Join-Path $ScriptRoot 'release_symbols.py'), 'write-manifest', '--platform', 'windows',
    '--version', $Version, '--bin-dir', $VBin, '--symbols-dir', $SymbolsOut)
Invoke-Native $HostPython $symbolArgs 'SYMBOLS.json' | Out-Host

# 離開 manifest 的 CLI 仍須回報同一份指紋（複製到沒有 manifest 的目錄再問）。
$verifyDir = Join-Path ([System.IO.Path]::GetTempPath()) ("sw-fp-" + [Guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $verifyDir -Force
try {
    Copy-Item -LiteralPath (Join-Path $VBin 'serialwrap.exe') -Destination (Join-Path $verifyDir 'serialwrap.exe')
    $env:SERIALWRAP_RELEASE_MANIFEST = $null
    Remove-Item Env:\SERIALWRAP_RELEASE_MANIFEST -ErrorAction SilentlyContinue
    $versionOut = ([string](& (Join-Path $verifyDir 'serialwrap.exe') --version 2>&1)).Trim()
} finally {
    Remove-Item -LiteralPath $verifyDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ($versionOut -ne "serialwrap $Version (code $fingerprint)") { Fail "離開 manifest 的 CLI 未回報預期指紋：'$versionOut'" }

# ---- 指標、manifest、內層 SHA256SUMS ----
[System.IO.File]::WriteAllText((Join-Path $RootBin 'current-release.json'),
    "{`"bundle_version`":`"$Version`",`"dir`":`"versions/$Version`"}`n", [System.Text.UTF8Encoding]::new($false))
Get-ChildItem -LiteralPath $VersionDir -Recurse -Force -Directory -Filter '__pycache__' | Remove-Item -Recurse -Force
$manifestArgs = @(
    '-I', '-B', $Helper, 'manifest', '--version-dir', $VersionDir, '--source-root', $SourceRoot,
    '--version', $Version, '--git-revision', $GitRevision, '--contract-revision', $ContractRevision,
    '--expected-fingerprint', $fingerprint, '--stage', "$Stage"
)
$validateArgs = @('-I', '-B', $Helper, 'validate', '--bundle-root', $Out, '--source-root', $SourceRoot, '--version', $Version)
if ($Com0comZip) {
    $manifestArgs += @('--com0com-dir', $Com0comDirectory, '--com0com-helper', $Com0comHelper)
    $validateArgs += '--require-com0com'
}
# 退役包沒有 bundle runtime，由建置機 Python 產生 manifest。
$manifestPython = if ($Stage -eq 3) { $HostPython } else { $PyExe }
Invoke-Native $manifestPython $manifestArgs 'manifest' | Out-Host
Invoke-Native $HostPython $validateArgs 'validate' | Out-Host

if ($ZipPath) {
    Invoke-Native $HostPython @('-I', '-B', $Helper, 'zip', '--bundle-root', $Out, '--output', $ZipPath) 'zip' | Out-Host
}

if ($SymbolsZipPath) {
    Invoke-Native $HostPython @('-I', '-B', $Helper, 'zip', '--bundle-root', $SymbolsOut, '--epoch-from', $Out, '--output', $SymbolsZipPath) 'symbols zip' | Out-Host
}
Write-Output $Out
