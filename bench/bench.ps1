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
  do {
    $n = $fam.Count
    $fam = @($fam + ($all | Where-Object { $fam -contains $_.ParentProcessId } | ForEach-Object ProcessId)) | Select-Object -Unique
  } while ($fam.Count -ne $n)
  return $fam
}
function Get-PrivMb($pids) {
  $perf = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object { $pids -contains [int]$_.IDProcess }
  $sum = ($perf | Measure-Object WorkingSetPrivate -Sum).Sum
  [pscustomobject]@{ Procs = @($perf).Count; PrivateMB = [math]::Round($sum / 1MB) }
}

$res = @()

# ---- WRisp ----
$env:WRISP_OPEN = ($urls -join ';')
$env:WRISP_SUSPEND_SECS = '45'
$w = Start-Process C:\WRisp\target\release\wrisp.exe -PassThru
Start-Sleep 35
$a = Get-PrivMb (Get-Tree $w.Id); $res += [pscustomobject]@{ Browser='WRisp'; When='35s, all 8 tabs loaded'; Procs=$a.Procs; PrivateMB=$a.PrivateMB }
Start-Sleep 55
$b = Get-PrivMb (Get-Tree $w.Id); $res += [pscustomobject]@{ Browser='WRisp'; When='90s, background tabs suspended'; Procs=$b.Procs; PrivateMB=$b.PrivateMB }
$wt = Get-Tree $w.Id
Stop-Process -Id $wt -Force -ErrorAction SilentlyContinue
Remove-Item Env:WRISP_OPEN, Env:WRISP_SUSPEND_SECS

Start-Sleep 5

# ---- Chrome (fresh profile, no extensions) ----
$prof = Join-Path $env:TEMP ("chrome-bench-" + [guid]::NewGuid().ToString('N'))
$chromeArgs = @("--user-data-dir=$prof", '--no-first-run', '--no-default-browser-check', '--new-window') + $urls
$c = Start-Process 'C:\Program Files\Google\Chrome\Application\chrome.exe' -ArgumentList $chromeArgs -PassThru
Start-Sleep 35
$a = Get-PrivMb (Get-Tree $c.Id); $res += [pscustomobject]@{ Browser='Chrome'; When='35s, all 8 tabs loaded'; Procs=$a.Procs; PrivateMB=$a.PrivateMB }
Start-Sleep 55
$b = Get-PrivMb (Get-Tree $c.Id); $res += [pscustomobject]@{ Browser='Chrome'; When='90s'; Procs=$b.Procs; PrivateMB=$b.PrivateMB }
$ct = Get-Tree $c.Id
Stop-Process -Id $ct -Force -ErrorAction SilentlyContinue
Start-Sleep 2
Remove-Item $prof -Recurse -Force -ErrorAction SilentlyContinue

$res | Format-Table -AutoSize | Out-String
