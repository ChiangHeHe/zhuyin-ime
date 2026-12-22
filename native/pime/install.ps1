# 把 zhuyin-native 裝成 PIME 的一個後端（使用說明見 docs/PIME-INSTALL.md，技術細節見 docs/MEMORY.md §6）。
#   .\install.ps1 -Stage <目錄>   只組出要放進 PIME 的 zhuyin\ 資料夾，不動系統（可先檢查內容）
#   .\install.ps1                 安裝或更新（需系統管理員）。更新前把現有的 zhuyin\ 備份成 zhuyin.prev\
#   .\install.ps1 -Rollback       用 zhuyin.prev\ 換回上一版（需系統管理員）。換之前把目前這版備份成 zhuyin.next\
#   .\install.ps1 -Uninstall      移除（需系統管理員）。zhuyin 還在任何鍵盤清單裡、或後端還在跑時什麼都不改、結束碼 2，
#                                 要先登出再登入再跑一次（見下面的警告）
#   .\install.ps1 -Keyboard add|remove   只改目前使用者的鍵盤清單（一般權限；run.ps1 用）。
#                                 add：加入本專案、其他輸入法照舊（原本有的留著），啟動器還不認得 zhuyin 時不改；
#                                 remove：拿掉本專案，拿掉了或還有人在用時結束碼 2（要登出）
#   .\install.ps1 -RestoreAll     用 backends.json.full 還原舊版 -OnlyZhuyin 拿掉的輸入法（跑完馬上登出）
# 不再提供 -OnlyZhuyin（從 backends.json 拿掉其他後端）：PIME 執行中拿掉後端，鍵盤清單裡還留著那些輸入法，
# Explorer 的 DLL 一呼叫就找不到後端，一秒當一次直到登出（2026-10-20 12:05）。改由 -Keyboard add 調整使用者的鍵盤清單。
# 同樣的理由，-Uninstall 只在沒人用 zhuyin 時才改 backends.json、regsvr32、刪檔
#   .\install.ps1 -From <目錄>    用已經組好的 zhuyin\ 資料夾安裝（Setup.exe 用；不需要 repo 與 Rust）
#   -WaitReady <秒>              -Keyboard add 先等 PIME 啟動器讀到 zhuyin 最多這麼久（Setup.exe 寫的 RunOnce 登入時用）
#   -Log <檔案>                   把輸出寫進記錄檔（install.cmd 提權執行時用，原視窗再顯示出來）
#   安裝／更新時順便把 PIME 升到最新版（Update-Pime）：預設從 GitHub 下載最新的 PIME 安裝檔（含 beta），
#   -PimeSetup <檔案> 改用這個安裝檔（Setup.exe 內附的），-NoPimeUpdate 不動 PIME
#   .\install.ps1 -FetchPime <目錄>  只下載最新的 PIME 安裝檔（驗 SHA-256）到目錄，印出路徑（build-setup.ps1 用）
# 一般使用者請直接雙擊同目錄的 install.cmd／uninstall.cmd／rollback.cmd（docs/PIME-INSTALL.md）
# 參數：-Pime PIME 安裝目錄、-Data 本專案 data\ 目錄（要有 lm.bo.bin、lexicon.bin、syllables.json）
# 結束碼：0 成功、1 失敗、2 要先登出再登入再跑一次（這次沒改 PIME）
#
# 警告：絕對不要停掉 PIMELauncher.exe（/quit 或結束行程）。PIME 2.0.0-beta 的 PIMETextService.dll 連不上啟動器時，
# 會在每個載入它的程式裡丟出沒人接的 C++ 例外（handleRpcResponse 對 null 呼叫 json::value()），Explorer 會一秒當一次。
# 所以更新時不停 PIME：執行中的 zhuyin-native.exe 與映射中的 lm.bo.bin、lexicon.bin 不能覆寫但可以改名，
# 先把舊檔改名成 *.old-<時間>，再放新檔；模型在下次載入時換新。執行檔：PIME v2.0.0-beta2 以上時結束舊的
# zhuyin-native（Restart-Backend，PIMELauncher 會開新版），更舊的 PIME 要重新登入才換新。
param(
  [string]$Pime = 'C:\Program Files (x86)\PIME',
  [string]$Data = (Join-Path $PSScriptRoot '..\..\data'),
  [string]$Stage = '',
  [switch]$Uninstall,
  [switch]$RestoreAll,
  [switch]$Rollback,
  [ValidateSet('add', 'remove')][string]$Keyboard = '',
  [string]$From = '',
  [int]$WaitReady = 0,
  [string]$Log = '',
  [string]$PimeSetup = '',
  [switch]$NoPimeUpdate,
  [string]$FetchPime = ''
)
$ErrorActionPreference = 'Stop'
if ($Log) { Start-Transcript -Path $Log -Force | Out-Null }
function Finish([int]$code = 0) {
  if ($Log) { Stop-Transcript | Out-Null }
  exit $code
}
# 任何錯誤：印出原因、結束碼 1（install.cmd 依此顯示失敗）
trap {
  Write-Host "失敗：$($_.Exception.Message)" -ForegroundColor Red
  Finish 1
}
$name = 'zhuyin'
$dest = Join-Path $Pime $name
$prev = Join-Path $Pime "$name.prev"
$next = Join-Path $Pime "$name.next"
$backends = Join-Path $Pime 'backends.json'
$full = "$backends.full"
$dlls = @((Join-Path $Pime 'x64\PIMETextService.dll'), (Join-Path $Pime 'x86\PIMETextService.dll'))
# ime.json 的 guid：TSF 的語言設定檔（鍵盤清單裡的「0404:{PIME 的 TIP}{這個}」）
$profileGuid = '{64B60746-4570-4343-A34A-85C12F03A93A}'

function Stamp { (Get-Date).ToString('yyyyMMddHHmmss') }

# 資料夾裡的檔案：相對路徑 → 完整路徑（略過更新留下的 *.old-*）
function Files-In([string]$dir) {
  $root = (Resolve-Path $dir).Path.TrimEnd([char]92)
  $files = @{}
  Get-ChildItem $root -Recurse -File | Where-Object Name -notlike '*.old-*' |
    ForEach-Object { $files[$_.FullName.Substring($root.Length + 1)] = $_.FullName }
  $files
}

# 要放進 zhuyin\ 的檔案：相對路徑 → 來源
function Source-Files {
  if ($From) {
    # 已經組好的資料夾（install.ps1 -Stage 的輸出）：裡面有什麼就裝什麼
    if (-not (Test-Path (Join-Path $From 'zhuyin-native.exe'))) { throw "$From 裡沒有 zhuyin-native.exe" }
    return Files-In $From
  }
  $exe = Join-Path $PSScriptRoot '..\target\release\zhuyin-native.exe'
  if (-not (Test-Path $exe)) { throw "找不到 $exe：先在 native\ 執行 cargo build --release" }
  $files = @{
    'zhuyin-native.exe'                 = $exe
    'THIRD-PARTY-NOTICES.txt'           = Join-Path $PSScriptRoot 'THIRD-PARTY-NOTICES.txt'
    'LICENSE-LGPL-2.1.txt'              = Join-Path $PSScriptRoot 'LICENSE-LGPL-2.1.txt'
    'data\models\lm.bo.bin'             = Join-Path $Data 'models\lm.bo.bin'
    'data\processed\lexicon.bin'        = Join-Path $Data 'processed\lexicon.bin'
    'data\processed\syllables.json'     = Join-Path $Data 'processed\syllables.json'
    "input_methods\$name\ime.json"      = Join-Path $PSScriptRoot 'ime.json'
    "input_methods\$name\icon.ico"      = Join-Path $PSScriptRoot 'icon.ico'
    "input_methods\$name\zh.ico"        = Join-Path $PSScriptRoot 'zh.ico'
    "input_methods\$name\en.ico"        = Join-Path $PSScriptRoot 'en.ico'
  }
  foreach ($k in $files.Keys) { if (-not (Test-Path $files[$k])) { throw "找不到 $($files[$k])" } }
  $files
}

# 放一個檔案：先複製成 .new，舊檔改名成 *.old-<時間>（執行中的執行檔、映射中的模型、詞典不能覆寫但可以改名），
# 再把 .new 改名過去；最後一步失敗就把舊檔改回來。兩次改名之間有一瞬間沒有這個檔（後端只在載入時開檔，
# 剛好撞上時載入失敗、之後會再試）。內容相同就不動
function Put-File([string]$from, [string]$to) {
  New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
  if ((Test-Path $to) -and (Get-FileHash $from).Hash -eq (Get-FileHash $to).Hash) { return }
  Copy-Item $from "$to.new" -Force
  $old = $null
  if (Test-Path $to) {
    $old = "$to.old-$(Stamp)"
    Move-Item $to $old
  }
  try { Move-Item "$to.new" $to } catch { if ($old) { Move-Item $old $to }; throw }
  # 沒被鎖的舊檔馬上刪；被鎖的（執行中的舊後端）留到下次更新。
  # 用 SilentlyContinue 而不是 try/catch：記錄檔（Start-Transcript）連被接住的錯誤都會寫成 TerminatingError，看起來像安裝失敗
  if ($old) { Remove-Item $old -Force -ErrorAction SilentlyContinue }
}

function Put-Files([string]$dir, $files) {
  # 上次更新留下、已經沒人用的舊檔
  Get-ChildItem $dir -Recurse -Filter '*.old-*' -ErrorAction SilentlyContinue |
    Remove-Item -Force -ErrorAction SilentlyContinue
  foreach ($k in $files.Keys) { Put-File $files[$k] (Join-Path $dir $k) }
}

# 整份複製（給 -Rollback 用的備份；備份沒人在用，舊的可以直接刪）
function Backup([string]$from, [string]$to) {
  if (Test-Path $to) { Remove-Item -Recurse -Force $to }
  Copy-Item -Recurse $from $to
  Get-ChildItem $to -Recurse -Filter '*.old-*' | Remove-Item -Force
}

# 整個資料夾一起刪：有任何檔案被用著就整個保留，都沒有才改名再刪。
# 不直接 Remove-Item -Recurse：它會先刪掉沒鎖的模型、詞典，最後才在執行檔失敗，後端重新載入就找不到檔
function Remove-Dir([string]$d) {
  if (-not (Test-Path $d)) { return }
  $gone = "$d.del-$(Stamp)"
  try {
    # 每個檔案都要能獨占開啟：執行中的執行檔不行（資料夾改名擋不住它，實測可以改名）
    foreach ($f in Get-ChildItem $d -Recurse -File) { [IO.File]::Open($f.FullName, 'Open', 'ReadWrite', 'None').Close() }
    # 改名：裡面有任何開著的檔案就失敗
    Rename-Item $d (Split-Path -Leaf $gone)
  } catch {
    Write-Host "$d 還在使用中，整個保留沒刪：登出再登入後再解除安裝一次" -ForegroundColor Yellow
    return
  }
  try { Remove-Item -Recurse -Force $gone } catch { Write-Host "$gone 沒刪乾淨，可以手動刪" -ForegroundColor Yellow }
}

# 不能寫成 @(… | ConvertFrom-Json)：PS 5.1 會把整個陣列當成一個元素包起來。
# 呼叫端要再包 @()：只有一筆時，函式的回傳值會被攤平成那一筆
function Read-Backends([string]$path) {
  $list = Get-Content -Raw -Encoding UTF8 $path | ConvertFrom-Json
  @($list)
}

# backends.json 用不含 BOM 的 UTF-8 寫回（PIMELauncher 用 Rust 解析）
function Write-Backends($list) {
  $json = ConvertTo-Json -InputObject @($list) -Depth 3
  [IO.File]::WriteAllText($backends, $json, (New-Object Text.UTF8Encoding $false))
}

function Register-Dlls([string]$flag) {
  foreach ($d in $dlls) {
    $p = Start-Process regsvr32.exe -ArgumentList (@('/s') + @($flag | Where-Object { $_ }) + @("`"$d`"")) -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 $flag $d 失敗（$($p.ExitCode)）" }
  }
}

# PIME 的 TIP（CLSID，大寫）；zhuyin 的語言設定檔沒註冊時是 $null
function Pime-Tip {
  $t = Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\CTF\TIP' |
    Where-Object { Test-Path "$($_.PSPath)\LanguageProfile\0x00000404\$profileGuid" } |
    Select-Object -First 1
  if ($t) { $t.PSChildName.ToUpper() }
}

# 啟動器只在啟動時讀 backends.json：每個 PIMELauncher 都在 backends.json 最後一次修改之後才啟動，才認得 zhuyin。
# 第一次安裝後還沒登出就把 zhuyin 加進鍵盤清單，程式一切過來，啟動器找不到後端
function Launcher-Ready {
  $l = @(Get-Process PIMELauncher -ErrorAction SilentlyContinue)
  if (-not $l -or -not (Test-Path $backends)) { return $false }
  # 有 worker 時只看 worker：watchdog 不讀 backends.json，開機後就一直在
  $w = @(Launcher-Workers)
  if ($w) { $l = @($w | ForEach-Object { Get-Process -Id $_.ProcessId -ErrorAction SilentlyContinue }) }
  $t = (Get-Item $backends).LastWriteTime
  foreach ($p in $l) {
    try { if (-not $p.StartTime -or $p.StartTime -le $t) { return $false } } catch { return $false }
  }
  $true
}

# PIME v2.0.0-beta4 起 PIMELauncher 分成兩個行程：watchdog 和 /worker。worker 不管怎麼結束，watchdog 都在 1 秒後
# 再開一個（PIMELauncher/src/main.rs run_watchdog），新的 worker 重讀 backends.json
function Launcher-Workers {
  Get-CimInstance Win32_Process -Filter "Name='PIMELauncher.exe'" |
    Where-Object { $_.CommandLine -match '\s/worker\b' -and $_.ExecutablePath -and $_.ExecutablePath.StartsWith($Pime, [StringComparison]::OrdinalIgnoreCase) }
}

# 只結束 worker，讓 watchdog 重開它、重讀 backends.json：改了 backends.json 不用登出。回傳啟動器是否已經認得新設定。
# 絕不結束 watchdog、不用 /quit（那樣啟動器就沒了，見檔頭警告）。沒有 worker（beta3 以前的結構）或 PIME 太舊就不做。
# 代價：重開那 1–2 秒，正在用 PIME 輸入法的程式按鍵直接交給程式（打出英文），之後 DLL 在背景重新連上。
# 2026-10-27 在 beta4 實測：結束 worker 1 秒後新 worker 起來，Explorer 沒有重開、沒有應用程式錯誤事件（1000／1002）
function Restart-LauncherWorker {
  $ver = Get-Content -Raw -ErrorAction SilentlyContinue (Join-Path $Pime 'version.txt')
  if (-not ($ver -and (Pime-VersionOk $ver.Trim()))) { return $false }
  $w = @(Launcher-Workers)
  if (-not $w) { return $false }
  foreach ($p in $w) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
  for ($i = 0; $i -lt 10 -and -not (Launcher-Ready); $i++) { Start-Sleep 1 }
  Launcher-Ready
}

# 照 native/src/pime.rs 的 pime_version_ok：2.0.0-beta2 以上（含正式版）的 DLL 才承受得了後端結束
function Pime-VersionOk([string]$v) {
  $base, $pre = $v -split '-', 2
  $major = 0
  [void][int]::TryParse(($base -split '\.')[0], [ref]$major)
  if ($major -lt 2 -or $base -ne '2.0.0') { return $major -ge 2 }
  if ($pre -match '^beta(\d+)$') { return [double]$Matches[1] -ge 2 }
  -not $pre
}

# 可以拿字串比大小的版本鍵：2.0.0-beta4 → 2.0.0 加 beta 序號；正式版（沒有後綴或 -stable）排在同號的 beta 後面
function Pime-VersionKey([string]$v) {
  $base, $pre = $v.Trim().TrimStart('v') -split '-', 2
  $b = [version]'0.0'
  [void][version]::TryParse($base, [ref]$b)
  $n = if (-not $pre -or $pre -eq 'stable') { [int]::MaxValue } elseif ($pre -match '^beta(\d*)$') { [int]('0' + $Matches[1]) } else { 0 }
  '{0:D5}.{1:D5}.{2:D5}.{3:D10}' -f $b.Major, $b.Minor, [Math]::Max($b.Build, 0), $n
}

# 下載 GitHub 上最新的 PIME 安裝檔（含 beta；只考慮 Pime-VersionOk 的版本），用 API 給的 SHA-256 驗證。
# 回傳 @{ Version; Path }；已經下載過、雜湊相同就不再下載
function Get-LatestPime([string]$dir) {
  [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
  # PowerShell 5.1 畫下載進度條會讓下載慢上數十倍
  $ProgressPreference = 'SilentlyContinue'
  $rels = Invoke-RestMethod -UseBasicParsing -Headers @{ 'User-Agent' = 'zhuyin-native-install' } 'https://api.github.com/repos/EasyIME/PIME/releases?per_page=20'
  $best = $rels | Where-Object { -not $_.draft } | ForEach-Object {
    $a = $_.assets | Where-Object { $_.name -like '*-setup.exe' -and $_.digest -like 'sha256:*' } | Select-Object -First 1
    if ($a) { [pscustomobject]@{ Version = $_.tag_name.TrimStart('v'); Asset = $a } }
  } | Where-Object { Pime-VersionOk $_.Version } | Sort-Object { Pime-VersionKey $_.Version } | Select-Object -Last 1
  if (-not $best) { throw 'GitHub 上找不到可用的 PIME 安裝檔（要 2.0.0-beta2 以上、附 SHA-256）' }
  $path = Join-Path $dir $best.Asset.name
  $hash = $best.Asset.digest.Substring(7)
  if (-not ((Test-Path $path) -and (Get-FileHash $path).Hash -eq $hash)) {
    New-Item -ItemType Directory -Force $dir | Out-Null
    Invoke-WebRequest -UseBasicParsing -OutFile $path $best.Asset.browser_download_url
    if ((Get-FileHash $path).Hash -ne $hash) { Remove-Item $path -Force; throw "$($best.Asset.name) 的 SHA-256 和 GitHub 上的不同，沒有安裝" }
  }
  @{ Version = $best.Version; Path = $path }
}

# PIME 目錄裡有沒有排在重開機才刪的檔案（PIME 重裝時刪不掉被鎖的 DLL 就這樣排）。有的話不能裝 PIME：
# 裝好的新檔下次開機會被刪掉（2026-10-26 x64\、x86\ 不見就是這樣），而 2.0.0-beta4 的安裝程式靜默執行時
# 看到這種排程會直接重開機（installer.nsi .onInit：PENDING_REBOOT_QUESTION /SD IDYES → Reboot）
function Pime-PendingDelete {
  $ops = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager' -Name PendingFileRenameOperations -ErrorAction SilentlyContinue).PendingFileRenameOperations
  [bool]($ops | Where-Object { $_ -and $_.IndexOf($Pime, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
}

# PIME 沒裝、DLL 不見、或比 $ver 舊時，靜默安裝 $setup。回傳有沒有裝。
# PIME 的安裝程式會停掉 PIMELauncher 再重開，並重寫 backends.json（之後的步驟會把 zhuyin 加回去，要登出再登入才生效）。
# 已裝的 PIME 是 2.0.0-beta 或更舊時，停掉啟動器會讓所有程式當掉（檔頭警告），所以那時不升級
function Update-Pime([string]$setup, [string]$ver) {
  $cur = Get-Content -Raw -ErrorAction SilentlyContinue (Join-Path $Pime 'version.txt')
  $cur = if ($cur) { $cur.Trim() } else { '' }
  $broken = [bool]($dlls | Where-Object { -not (Test-Path $_) })
  if (-not $broken -and (Pime-VersionKey $cur) -ge (Pime-VersionKey $ver)) {
    Write-Host "PIME $cur 已經是最新版"
    return $false
  }
  if ($cur -and -not $broken -and -not (Pime-VersionOk $cur)) {
    Write-Host "PIME $cur 太舊，執行中升級會讓程式當掉，沒有升級。請登出再登入後，自己執行 PIME $ver 的安裝檔" -ForegroundColor Yellow
    return $false
  }
  if (Pime-PendingDelete) {
    Write-Host "PIME 有檔案排在重開機時刪除，現在裝 PIME $ver 的話，裝好的檔案重開機後會被刪掉。請先重新開機，再執行一次" -ForegroundColor Yellow
    return $false
  }
  Write-Host "安裝 PIME $ver（目前：$(if ($cur) { $cur } else { '沒有' })$(if ($broken) { '，DLL 不見' })）"
  # PIME 的安裝程式會把它所有的輸入法（新酷音、小麥注音等）加進鍵盤清單（2026-10-27 裝 beta4 後多了 5 個，
  # Windows 還切到新酷音）。裝完把清單換回裝之前的樣子：原本有的留著，原本沒有的拿掉。
  # ponytail: 用別的管理員帳號提權時讀寫的是那個帳號的清單，使用者自己的清單不會換回
  $before = Get-WinUserLanguageList
  $p = Start-Process $setup '/S' -Wait -PassThru
  if ($p.ExitCode -ne 0) { throw "PIME 安裝程式失敗（結束碼 $($p.ExitCode)）" }
  Set-WinUserLanguageList $before -Force
  Write-Host '鍵盤清單：換回安裝 PIME 之前的樣子'
  $true
}

# 改目前使用者的鍵盤清單（等同在「設定」裡加入／移除鍵盤；不動 backends.json）。回傳有沒有改
#   add     加入本專案，其他輸入法不動（原本有新酷音就留著；沒有的由 Update-Pime 裝完 PIME 後拿掉）
#   remove  拿掉本專案
function Set-Keyboard([string]$mode) {
  $langs = Get-WinUserLanguageList
  $zh = $langs | Where-Object LanguageTag -eq 'zh-Hant-TW'
  if ($mode -eq 'remove') {
    if (-not $zh) { return $false }
    $keep = @($zh.InputMethodTips | Where-Object { $_ -notmatch [regex]::Escape($profileGuid) })
  } else {
    $tip = Pime-Tip
    if (-not $tip) {
      Write-Host '鍵盤清單沒改：Windows 裡沒有註冊「注音 (zhuyin-native)」。再執行一次 install.cmd' -ForegroundColor Yellow
      return $false
    }
    if (-not (Launcher-Ready)) {
      Write-Host '鍵盤清單沒改：PIME 還沒讀到新的設定。登出再登入後，再執行一次 install.cmd，就會自動加入「注音 (zhuyin-native)」' -ForegroundColor Yellow
      return $false
    }
    if (-not $zh) { $langs.Add('zh-Hant-TW'); $zh = $langs | Where-Object LanguageTag -eq 'zh-Hant-TW' }
    $pimeTip = "0404:$tip"
    $keep = @($zh.InputMethodTips)
    if (-not ($keep -match [regex]::Escape($profileGuid))) { $keep += "$pimeTip$profileGuid" }
  }
  if (($zh.InputMethodTips -join ',') -eq ($keep -join ',')) { return $false }
  $zh.InputMethodTips.Clear()
  foreach ($t in $keep) { $zh.InputMethodTips.Add($t) }
  Set-WinUserLanguageList $langs -Force
  $true
}

# 還有誰在用 zhuyin：已登入使用者的鍵盤清單（一般權限只讀得到自己的）、PIME 目錄裡的後端行程
function In-Use {
  $why = @()
  foreach ($u in Get-ChildItem 'Registry::HKEY_USERS' -ErrorAction SilentlyContinue) {
    $up = Join-Path $u.PSPath 'Control Panel\International\User Profile'
    foreach ($lang in Get-ChildItem $up -ErrorAction SilentlyContinue) {
      if ($lang.Property -match [regex]::Escape($profileGuid)) { $why += "使用者 $($u.PSChildName) 的鍵盤清單（$($lang.PSChildName)）" }
    }
  }
  foreach ($p in Get-Process zhuyin-native -ErrorAction SilentlyContinue) {
    # 讀不到路徑（別的使用者的行程）也算
    if (-not $p.Path -or $p.Path.StartsWith($Pime, [StringComparison]::OrdinalIgnoreCase)) { $why += "後端行程（PID $($p.Id)）" }
  }
  $why
}

# 解除安裝的第一段：從目前使用者的鍵盤清單拿掉 zhuyin，再確定沒人在用。
# 剛拿掉時，執行中的程式還可能切到它，所以也要登出。回傳可不可以進第二段（改 backends.json、regsvr32、刪檔）
function Ready-ToRemove {
  $why = @()
  if (Set-Keyboard 'remove') { $why += '剛從鍵盤清單拿掉，執行中的程式還認得它' }
  $why += @(In-Use)
  if (-not $why) { return $true }
  Write-Host '「注音 (zhuyin-native)」還在使用中：' -ForegroundColor Yellow
  foreach ($w in $why) { Write-Host "  - $w" }
  Write-Host '這次沒有改 backends.json、沒有重新註冊、沒有刪檔。請登出再登入，再解除安裝一次' -ForegroundColor Yellow
  $false
}

if ($Stage) {
  Put-Files (Join-Path $Stage $name) (Source-Files)
  Write-Host "已組出 $(Join-Path $Stage $name)"
  Finish
}

if ($FetchPime) {
  Write-Output (Get-LatestPime $FetchPime).Path
  Finish
}

if ($Keyboard -eq 'add') {
  # 登入時 RunOnce 和 PIMELauncher（HKLM Run）一起啟動，先後不定
  for ($i = 0; $i -lt $WaitReady -and -not ((Pime-Tip) -and (Launcher-Ready)); $i++) { Start-Sleep 1 }
  if (Set-Keyboard 'add') { Write-Host '鍵盤清單：已加入「注音 (zhuyin-native)」' }
  Finish
}
if ($Keyboard -eq 'remove') {
  if (Ready-ToRemove) { Finish } else { Finish 2 }
}

$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw '要用系統管理員權限的 PowerShell 執行' }

if ($Rollback) {
  if (-not (Test-Path $prev)) { throw "找不到 $prev，沒有上一版可以換回" }
  # 目前這版留一份：換回之後發現上一版更糟，可以手動從 zhuyin.next\ 拿回來
  if (Test-Path $dest) { Backup $dest $next }
  $files = Files-In $prev
  Put-Files $dest $files
  # 目前這版多出來、上一版沒有的檔案拿掉（被鎖的改名成 *.old-*，下次更新刪）
  foreach ($f in Get-ChildItem $dest -Recurse -File) {
    $rel = $f.FullName.Substring($dest.Length + 1)
    if ($f.Name -like '*.old-*' -or $files.ContainsKey($rel)) { continue }
    try { Remove-Item $f.FullName -Force } catch { Move-Item $f.FullName "$($f.FullName).old-$(Stamp)" }
  }
  Write-Host "已換回上一版（$prev；換之前的版本在 $next）。模型在下次載入時換回；執行檔要重新登入才換回"
  Finish
}

# 舊版 -OnlyZhuyin 留下的完整清單，只留資料夾還在的後端（已經移除的輸入法加回去，啟動器會找不到）
function Full-List {
  @(Read-Backends $full | Where-Object { -not $_.workingDir -or (Test-Path (Join-Path $Pime $_.workingDir)) })
}

if ($RestoreAll) {
  if (-not (Test-Path $full)) { throw "找不到 $full，沒有可還原的清單" }
  Register-Dlls '/u'
  Write-Backends (Full-List)
  Remove-Item $full
  Register-Dlls ''
  Write-Host '已還原 PIME 全部輸入法。請馬上登出再登入'
  Finish
}

if ($Uninstall) {
  if (-not (Ready-ToRemove)) { Finish 2 }
  if (Test-Path $backends) {
    $list = @(Read-Backends $backends)
    $installed = [bool]($list | Where-Object { $_.name -eq $name })
    # 舊版 -OnlyZhuyin 留下的狀態：用完整清單，下面重新註冊時其他輸入法就回來了
    $hidden = Test-Path $full
    if ($hidden) { $list = Full-List }
    if ($installed -or $hidden) {
      # 先在後端還在時取消註冊（把 PIME 的輸入法全部移掉），再改清單、重新註冊其餘輸入法
      Register-Dlls '/u'
      Write-Backends @($list | Where-Object { $_.name -ne $name })
      Register-Dlls ''
    }
    if ($hidden) { Remove-Item $full }
  }
  foreach ($d in @($dest, $prev, $next)) { Remove-Dir $d }
  Write-Host '已移除'
  Finish
}

# 換成新執行檔：結束執行中的舊後端，PIMELauncher 約 1 秒後用新執行檔重開。只結束 zhuyin\ 底下的 zhuyin-native，
# 絕不碰 PIMELauncher（見檔頭警告）。只在 PIME v2.0.0-beta2 以上做：舊版 DLL 遇到後端結束會讓程式當掉。
# ponytail: 停手不到 30 秒（save_delay）就安裝時，最後幾句的學習還沒寫進 adapter.json，會少記
function Restart-Backend {
  $ps = @(Get-Process zhuyin-native -ErrorAction SilentlyContinue |
      Where-Object { $_.Path -and $_.Path.StartsWith("$dest\", [StringComparison]::OrdinalIgnoreCase) })
  if (-not $ps) { return $false }
  $ps | Stop-Process -Force -ErrorAction SilentlyContinue
  $true
}

# PIME 升到最新版（DLL 不見時也重裝）。一定要在讀 backends.json 之前：PIME 的安裝程式會重寫它。
# 下載失敗（離線）而 PIME 完整時照常安裝本專案
if (-not $NoPimeUpdate) {
  try {
    $setup = if ($PimeSetup) {
      @{ Path = $PimeSetup; Version = ([IO.Path]::GetFileName($PimeSetup) -replace '^PIME-(.+)-setup\.exe$', '$1') }
    } else { Get-LatestPime (Join-Path $env:TEMP 'zhuyin-pime-setup') }
    if (Update-Pime $setup.Path $setup.Version) { Write-Host "已安裝 PIME $($setup.Version)" }
  } catch {
    if ($dlls | Where-Object { -not (Test-Path $_) }) { throw }
    Write-Host "沒有更新 PIME（$($_.Exception.Message)），照常安裝" -ForegroundColor Yellow
  }
}

# DLL 不見時登錄檔還在（Pime-Tip 照樣找得到），每個程式都載不到輸入法、按鍵原樣放行。
# 2026-10-26 重開機後 x64\、x86\ 整個不見，完全打不出注音（docs/PIME-NOTES.md §4b）
foreach ($d in $dlls) { if (-not (Test-Path $d)) { throw "找不到 $d：PIME 不完整，先重新安裝 PIME（不用先解除安裝），再執行一次" } }
$files = Source-Files
$oldExe = Join-Path $dest 'zhuyin-native.exe'
$exeChanged = -not ((Test-Path $oldExe) -and (Get-FileHash $oldExe).Hash -eq (Get-FileHash $files['zhuyin-native.exe']).Hash)
$list = @(Read-Backends $backends)
$installed = [bool]($list | Where-Object { $_.name -eq $name })
Copy-Item $backends "$backends.bak" -Force
if (Test-Path $dest) {
  # 備份目前這版給 -Rollback 用。重裝同一個執行檔（例如連裝兩次）不覆蓋，不然上一版會被換成這一版
  if (-not $exeChanged -and (Test-Path $prev)) { Write-Host "執行檔和目前裝的相同，保留原本的 $prev" } else { Backup $dest $prev }
}
# PIME 太舊（< 2.0.0-beta2）時後端不能重開，執行中的舊後端閒置卸載後會重讀模型與詞典；新格式它讀不了，
# 要登出才打得出注音。這時先只換執行檔等其他檔，data\ 等登出後（新版後端在跑）再執行一次才換
$pimeVer = Get-Content -Raw -ErrorAction SilentlyContinue (Join-Path $Pime 'version.txt')
$pimeOk = $pimeVer -and (Pime-VersionOk $pimeVer.Trim())
$running = [bool](Get-Process zhuyin-native -ErrorAction SilentlyContinue |
    Where-Object { -not $_.Path -or $_.Path.StartsWith($Pime, [StringComparison]::OrdinalIgnoreCase) })
# 沒登出就再執行一次：執行檔已經相同，但舊後端還在跑。它的執行檔改名成 *.old-<時間>、刪不掉，用這個認
$oldExes = Join-Path $dest 'zhuyin-native.exe.old-*'
Remove-Item $oldExes -Force -ErrorAction SilentlyContinue
$oldRunning = ($exeChanged -and $running) -or (Test-Path $oldExes)
$held = @()
if ($installed -and -not $pimeOk -and $oldRunning) {
  $held = @($files.Keys | Where-Object { $_ -like 'data\*' -and (Test-Path (Join-Path $dest $_)) })
  foreach ($k in $held) { $files.Remove($k) }
}
Put-Files $dest $files
if (-not $installed) {
  $list += [pscustomobject]@{ name = $name; command = "$name\zhuyin-native.exe"; workingDir = $name; params = 'pime' }
  Write-Backends $list
}
# 上次註冊失敗（或被別的程式取消註冊）時補註冊
$registered = [bool](Pime-Tip)
if (-not $registered) { Register-Dlls '' }
if (-not $installed) {
  Write-Host "已安裝到 $dest（backends.json 備份在 backends.json.bak）"
  if (Restart-LauncherWorker) {
    Write-Host 'PIMELauncher 已重讀設定（只重開 worker），不用登出'
  } else {
    Write-Host '接著：登出再登入，再執行一次 install.cmd（會把「注音 (zhuyin-native)」加進鍵盤清單）'
  }
} else {
  if (-not $registered) { Write-Host '輸入法沒有註冊在 Windows 裡，已重新註冊：請登出再登入' }
  Write-Host "已更新 $dest（上一版在 $prev，可用 -Rollback 換回）"
  if ($held) {
    Write-Host '模型與詞典這次沒換：執行中的舊後端讀不了新格式。請登出再登入後，再執行一次 install.cmd' -ForegroundColor Yellow
  } else {
    Write-Host '模型在下次載入時換新（閒置卸載後或切回這個輸入法時）'
  }
  if ($pimeOk) {
    if (-not $exeChanged) {
      Write-Host '執行檔和目前裝的相同，後端照常執行'
    } elseif (Restart-Backend) {
      Write-Host '執行檔：已結束舊的後端，PIMELauncher 約 1 秒後開新版（組字中的字會清掉；停手不到 30 秒的話最後幾句的學習會少記）'
    } else {
      Write-Host '執行檔：後端沒在執行，下次打字就是新版'
    }
  } else {
    Write-Host '執行檔要登出再登入才換新（PIME 升到 2.0.0-beta2 以上就不用）'
  }
}
Finish
