$urls = @(
  'https://en.wikipedia.org/wiki/Rust_(programming_language)',
  'https://github.com/rust-lang/rust',
  'https://www.rust-lang.org/',
  'https://news.ycombinator.com/',
  'https://developer.mozilla.org/en-US/',
  'https://docs.rs/',
  'https://www.bbc.com/news',
  'https://example.com/'
)
function Get-Tree([int]$root) {
  $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
  $fam = @($root)
  do { $n = $fam.Count; $fam = @($fam + ($all | Where-Object { $fam -contains $_.ParentProcessId } | ForEach-Object ProcessId)) | Select-Object -Unique } while ($fam.Count -ne $n)
  return $fam
}
function Get-PrivMb($pids) {
  $perf = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object { $pids -contains [int]$_.IDProcess }
  [math]::Round((($perf | Measure-Object WorkingSetPrivate -Sum).Sum) / 1MB)
}
$stats = Join-Path $env:TEMP 'wrisp-stats.txt'
$res = @()

function Run-WRisp($label, $envs, $waits) {
  foreach ($k in $envs.Keys) { Set-Item "Env:$k" $envs[$k] }
  $env:WRISP_OPEN = ($urls -join ';'); $env:WRISP_STATS_FILE = $stats
  Remove-Item $stats -ErrorAction SilentlyContinue
  $p = Start-Process C:\WRisp\target\release\wrisp.exe -PassThru
  $t = 0
  foreach ($w in $waits) {
    Start-Sleep ($w - $t); $t = $w
    $mb = Get-PrivMb (Get-Tree $p.Id)
    $st = if (Test-Path $stats) { (Get-Content $stats -Raw).Trim() } else { '' }
    $script:res += [pscustomobject]@{ Config = $label; At = "${w}s"; PrivateMB = $mb; Stats = $st }
  }
  Stop-Process -Id (Get-Tree $p.Id) -Force -ErrorAction SilentlyContinue
  foreach ($k in $envs.Keys) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
  Remove-Item Env:WRISP_OPEN, Env:WRISP_STATS_FILE -ErrorAction SilentlyContinue
  Start-Sleep 4
}

# 1) engine/flags only: no ad blocking, no sleep, no destroy
Run-WRisp 'A flags only (no adblock, no sleep)' @{ WRISP_ADBLOCK='0'; WRISP_SLEEP_SECS='9999'; WRISP_SUSPEND_SECS='9999' } @(35)
# 2) + adblock
Run-WRisp 'B + adblock' @{ WRISP_SLEEP_SECS='9999'; WRISP_SUSPEND_SECS='9999' } @(35)
# 3) + stage-1 nap (pause/trim, pages kept), nap after 15s
Run-WRisp 'C + nap (no destroy)' @{ WRISP_SLEEP_SECS='15'; WRISP_SUSPEND_SECS='9999' } @(35, 60)
# 4) full: nap 15s, destroy 45s
Run-WRisp 'D full (nap 15s, destroy 45s)' @{ WRISP_SLEEP_SECS='15'; WRISP_SUSPEND_SECS='45' } @(35, 90)

# Chrome baseline
$prof = Join-Path $env:TEMP ("chrome-bench-" + [guid]::NewGuid().ToString('N'))
$c = Start-Process 'C:\Program Files\Google\Chrome\Application\chrome.exe' -ArgumentList (@("--user-data-dir=$prof", '--no-first-run', '--no-default-browser-check', '--new-window') + $urls) -PassThru
Start-Sleep 35
$res += [pscustomobject]@{ Config = 'Chrome (fresh profile)'; At = '35s'; PrivateMB = (Get-PrivMb (Get-Tree $c.Id)); Stats = '' }
Stop-Process -Id (Get-Tree $c.Id) -Force -ErrorAction SilentlyContinue
Start-Sleep 2; Remove-Item $prof -Recurse -Force -ErrorAction SilentlyContinue

$res | Format-Table -AutoSize -Wrap | Out-String -Width 200
