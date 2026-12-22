# DeepSeek Harness Original Baseline

Point-in-time baseline for the original upstream DeepSeek Harness 0.3.0-rc.4 installation and bundled web host on this Windows machine, measured 2026-12-23 around 00:44–00:47 +07:00 on the `rust-rewrite` branch. Every number below comes from a measurement recorded here; items that were not measured are listed under "Not measured and limitations". The Rust rewrite is not benchmarked in this report.

## Headline numbers

| Metric | Median / value | Notes |
|---|---:|---|
| Installed app directory | 1,177,725,394 B (1,123.17 MiB; 1.097 GiB) | 8,036 files; excludes user data |
| `resources/app.asar` | 244,857,701 B (233.52 MiB) | one file |
| `resources/` total | 791,738,508 B (755.06 MiB) | 7,961 files |
| Cold web host, TCP accept | 3,810 ms | n=3, range 3,564–4,044 ms |
| Cold web host, authenticated HTTP 200 | 4,606 ms | n=3, range 4,248–4,863 ms |
| Warm web host, TCP accept | 3,607 ms | n=3, range 3,538–3,641 ms |
| Warm web host, authenticated HTTP 200 | 4,320 ms | n=3, range 4,226–4,501 ms |
| Idle process tree working set | 348,291,072 B (332.16 MiB) | 3 processes; 9 samples from 3 cold runs |
| Idle host-only working set | 329,011,200 B (313.77 MiB) | `DeepSeek Harness.exe` only |
| Idle process count | 3 | `cmd.exe` + `conhost.exe` + `DeepSeek Harness.exe` in every sample |
| Built frontend, shell + plugins | 33,324,890 B (31.78 MiB) | 224 files; `frontend-dist/` total is 226 files / 33,378,869 B |
| Node.js floor | `^24.22.3 \|\| >=26.13.1` | root package.json `engines.node` |
| Electron | 44.11.5 | declared `^44.11.5`; lockfile and installed `version` file are 44.11.5 |
| Original workspace projects | 472 | lead's `pnpm install` output; independent package.json count agrees (471 non-root + root) |

## Environment and versions

| Item | Value | Source |
|---|---|---|
| Measurement date | 2026-12-23; host runs 00:44:39–00:46:07 +07:00 (Asia/Bangkok); static sizes read 00:36–00:47 | run `startedAt` fields in `.local/baseline/runs/` |
| Machine | ASUS VivoBook_ASUSLaptop X521IA_D533IA; board X521IA; BIOS X521IA.301 | registry `HKLM:\HARDWARE\DESCRIPTION\System\BIOS` |
| OS | `Microsoft Windows NT 10.0.26300.0`; registry ProductName "Windows 10 Home Single Language"; DisplayVersion "26H2"; CurrentBuild 26300; UBR 10251; EditionID CoreSingleLanguage; InstallationType Client | `[Environment]::OSVersion` and `HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion` (ProductName is verbatim registry text) |
| CPU | AMD Ryzen 5 4500U with Radeon Graphics; AMD64 Family 23 Model 96 Stepping 1; 6 logical processors; x64 | registry `HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0` and its 6 subkeys; `NUMBER_OF_PROCESSORS`; `PROCESSOR_ARCHITECTURE` |
| Physical memory | 7,969,464,320 B total (7,600.27 MiB; 7.42 GiB); 885,350,400 B available (88% in use) at first snapshot; 2,062,635,008 B available (74% in use) at 00:46:37 | `GlobalMemoryStatusEx` via P/Invoke; `Get-Counter '\Memory\Available MBytes'` returned 1018 MB at the first snapshot |
| PowerShell | Windows PowerShell 5.1.26100.10248 | `$PSVersionTable.PSVersion` |
| System Node | v26.14.0 at `C:\Program Files\nodejs\node.exe` | `node --version` |
| pnpm | not on PATH; repository declares `packageManager: pnpm@11.28.5`; bundled runtime `versions.json` lists node 24.22.3 and pnpm 11.28.5 | `Get-Command pnpm.cmd`; root [package.json](../package.json); installed `resources\runtime\versions.json` |
| Checkout | branch `rust-rewrite`; HEAD subject "Merge pull request #10732 from deepseek-harness/worktree-sync-release-dsh-0.3.0-0.3.0-rc.4-to-master"; tag `dsh-v0.3.0-rc.4` exists | `git branch --show-current`, `git log -1 --oneline`, `git tag --list` |
| Installed app | `C:\Users\ASUS\AppData\Local\Programs\DeepSeek Harness`; `DeepSeek Harness.exe` FileVersion 0.3.0-rc.4, ProductVersion 0.3.0.0; asar root `@deepseek-ai/dsh-desktop` 0.3.0-rc.4; asar `dsh/package.json` is `@deepseek-ai/dsh-desktop-runtime` 0.3.0-rc.4 | executable version info; asar header parsed with `.local/baseline/inspect-asar.cjs` |
| Installed boot metadata | `boot.json`: top-level rev `715c79c68c82`; `release.version` 0.3.0-rc.4; `release.commit` `63fc956`; 97 boot entries | workspace `frontend-dist/boot.json` and saved `.local/original-boot.json` (identical values) |
| Frontend provenance | `frontend-dist/UPSTREAM_FRONTEND.txt`: prebuilt original frontend, version 0.3.0-rc.4, commit `63fc956`, source installed upstream `app.asar`, 97 original client plugins | `frontend-dist/UPSTREAM_FRONTEND.txt` |
| Bundled runtime | `resources/runtime/primary-runtime/runtime.json`: desktopVersion 0.3.0-rc.4, platform win32, arch x64, node 24.22.3, pnpm 11.28.5, python 3.12.14; installed `version` file 44.11.5 | installed runtime files |
| Node.js floor | `^24.22.3 \|\| >=26.13.1` | root [package.json](../package.json) `engines.node` |
| Electron | declared `"electron": "^44.11.5"` in devDependencies; [pnpm-lock.yaml](../pnpm-lock.yaml) resolves `electron@44.11.5`; installed `version` file is `44.11.5` | [apps/desktop/package.json](../apps/desktop/package.json), lockfile, installed app |
| Original workspace project count | 472 (lead's `pnpm install` output; output file not found in workspace). Independent count from [pnpm-workspace.yaml](../pnpm-workspace.yaml) package patterns: 471 non-root `package.json` + root = 472 | lead report; `Get-ChildItem` glob count over `vendor\*`, `vendor\im\*`, `packages\*\*`, `native\system`, `native\system\packages\*`, `apps\*`, `benchmarks`, `website`, `python\sdk-runtime` |

WMI/CIM reads were denied in this shell: `Get-CimInstance Win32_Processor`, `Win32_OperatingSystem`, and `Win32_ComputerSystem` all returned `Access denied` (HRESULT `0x80041003`). Hardware, OS, process-parent, and memory facts above therefore use the registry, environment variables, `GlobalMemoryStatusEx`, `Get-Counter`, and Toolhelp32 snapshots (`CreateToolhelp32Snapshot` with `PROCESSENTRY32.th32ParentProcessID`). CPU core count (as distinct from logical processors) and GPU were not read.

## Installed app footprint

Path measured: `C:\Users\ASUS\AppData\Local\Programs\DeepSeek Harness`. Sizes are logical file lengths in bytes (`Get-ChildItem -Recurse -Force -File | Measure-Object Length -Sum`), not allocated size on disk. User data directories (`%USERPROFILE%\.dsh`, `%APPDATA%`, plain `%LOCALAPPDATA%` app data) and installer registry entries are excluded; only the install directory tree is counted.

| Scope | Files | Bytes | MiB |
|---|---:|---:|---:|
| Installed app directory, recursive | 8,036 | 1,177,725,394 | 1,123.17 |
| — `resources/`, recursive | 7,961 | 791,738,508 | 755.06 |
| — everything outside `resources/` | 75 | 385,986,886 | 368.11 |
| `resources/app.asar` | 1 | 244,857,701 | 233.52 |
| `resources/app.asar.unpacked/` | 1,755 | 276,094,240 | 263.30 |
| `resources/runtime/` | 6,200 | 270,412,626 | 257.89 |
| other 5 files directly in `resources/` (`app-update.yml`, `default_app.asar`, `elevate.exe`, `icon.png`, `tray.ico`) | 5 | 373,941 | 0.36 |
| `locales/` | 55 | 50,643,459 | 48.30 |

`resources/` decomposes exactly as 244,857,701 + 276,094,240 + 270,412,626 + 373,941 = 791,738,508 bytes. `DeepSeek Harness.exe` alone is 246,534,640 bytes. The `app.asar` header lists 23,208 file entries.

Exact footprint command:

```powershell
$app = Join-Path $env:LOCALAPPDATA 'Programs\DeepSeek Harness'
$all = Get-ChildItem -LiteralPath $app -Recurse -Force -File
$all.Count; ($all | Measure-Object Length -Sum).Sum
(Get-Item (Join-Path $app 'resources\app.asar')).Length
foreach ($sub in 'resources','resources\app.asar.unpacked','resources\runtime','locales') {
  $f = Get-ChildItem -LiteralPath (Join-Path $app $sub) -Recurse -Force -File
  '{0}: files={1} bytes={2}' -f $sub, $f.Count, ($f | Measure-Object Length -Sum).Sum
}
```

## Original web host startup

Launch path: `resources\runtime\cli\bin\dsh.cmd` in the installed app. Its full contents (it runs the bundled Electron binary as Node, not the system Node):

```bat
@echo off
setlocal DisableDelayedExpansion
set "ELECTRON_RUN_AS_NODE=1"
"%~dp0..\..\..\..\DeepSeek Harness.exe" --expose-internals "%~dp0..\..\..\app.asar\dsh\node_modules\@deepseek-ai\dsh-desktop-host\lib\cli.js" %*
exit /b %errorlevel%
```

Method: the harness `.local/baseline/measure-run.ps1` cleared inherited `DSH_HOME`, `DSH_INSTALL_DIR`, `DSH_NODE_EXECUTABLE`, `DSH_PROFILE`, `DSH_PROFILE_DIR`, `DSH_SESSION_ID`, `DSH_SHELL`, `DSH_WEB_URL`, `DEEPSEEK_API_KEY`, and `DEEPSEEK_BASE_URL` from its process environment, set `DSH_HOME` to a new directory under `.local/baseline/` (nothing copied from the user home), started a `Stopwatch`, and launched the host hidden:

```powershell
$dsh = Join-Path $env:LOCALAPPDATA 'Programs\DeepSeek Harness\resources\runtime\cli\bin\dsh.cmd'
$env:DSH_HOME = Join-Path (Get-Location).Path '.local\baseline\home-cold-1'
$proc = Start-Process -FilePath $env:ComSpec -PassThru -WindowStyle Hidden `
  -ArgumentList ('/d /s /c ""{0}" web --no-open --port 3998"' -f $dsh) `
  -RedirectStandardOutput .local\baseline\logs\<tag>.raw.out.log `
  -RedirectStandardError  .local\baseline\logs\<tag>.raw.err.log
```

Readiness was measured from the Stopwatch started immediately before `Start-Process`: first TCP connect to `127.0.0.1:3998` (15 ms connect wait, loop sleep 10 ms), then the host's printed `?token=` URL was read from stdout (shared read while the process holds the file) and fetched with `HttpWebRequest` (`Timeout` 3000 ms, `AllowAutoRedirect=true`, `KeepAlive=false`, fresh `CookieContainer`). The host was considered ready when that authenticated `GET` returned HTTP 200 with a non-empty body containing `__DSH_BOOT__`. An unauthenticated `GET /` probe on this host returned HTTP 401. Every measured run (7 of 7) returned HTTP 200, a 51,442-byte HTML body, and `__DSH_BOOT__=true`; host stdout was exactly one line, `dsh web: http://127.0.0.1:3998/?token=[redacted]` (49 bytes after redaction), and stderr was empty.

| Run (started +07:00) | DSH_HOME | Condition | TCP accept (ms) | Token observed (ms) | HTTP 200 boot shell (ms) |
|---|---|---|---:|---:|---:|
| warm-up (00:44:39), excluded | `home-warmup` | fresh empty dir | 3,927 | 4,087 | 4,638 |
| cold-1 (00:45:02) | `home-cold-1` | fresh empty dir | 3,810 | 3,987 | 4,606 |
| cold-2 (00:45:15) | `home-cold-2` | fresh empty dir | 4,044 | 4,266 | 4,863 |
| cold-3 (00:45:28) | `home-cold-3` | fresh empty dir | 3,564 | 3,707 | 4,248 |
| **cold median (n=3)** | | | **3,810** | **3,987** | **4,606** |
| warm-1 (00:45:48) | `home-cold-1` | reused initialized home | 3,641 | 3,767 | 4,320 |
| warm-2 (00:45:54) | `home-cold-1` | reused initialized home | 3,538 | 3,699 | 4,226 |
| warm-3 (00:46:01) | `home-cold-1` | reused initialized home | 3,607 | 3,796 | 4,501 |
| **warm median (n=3)** | | | **3,607** | **3,767** | **4,320** |

"Token observed" is when the poller saw the log line, not a host-emitted timestamp. "Cold" here means a brand-new empty `DSH_HOME`; the OS file cache was already warm from earlier probes. Two earlier probe launches (excluded from the medians) show the warm-up effect: the first probe (fresh `home-explore`) reached TCP accept in 13,349 ms and the next (fresh `home-explore2`) in 7,002 ms; after those, the excluded fresh-home warm-up run reached TCP accept in 3,927 ms. Treat 3,810 ms / 4,606 ms as a best-case fresh-home baseline on an already-used machine, not as a reboot-cold measurement.

Process teardown: after each run the harness attempted `& "$env:SystemRoot\System32\taskkill.exe" /PID <root cmd pid> /T /F`. In all 7 runs it returned exit code 1 with `ERROR: Access denied`. A control test with the same `taskkill /PID <pid> /T /F` on an unrelated plain `cmd.exe /c ping ...` child also returned `ERROR: Access denied`, so this shell environment denies `taskkill`; the host was not the cause. The fallback enumerated the process tree rooted at the spawned `cmd.exe` via Toolhelp32, called `Stop-Process -Id <pid> -Force` for each remaining PID (cmd, conhost, host), waited, then verified with `netstat -ano` that no socket was LISTENING on port 3998 and that none of the tree PIDs remained. Every run recorded `listeningAfter=false` and `treeEmptyAfter=true`. The user's running app on port 49874 (PID 12652) and the reference host on port 3999 (PID 5544) were still listening before and after all runs and were not touched or measured. No processes started in the measurement window (00:40–00:48) remain, and nothing is listening on port 3998.

## Idle memory and process count

During each of the 3 cold runs, after HTTP readiness the harness waited 2,000 ms and then took 3 samples 2,000 ms apart (9 samples total). Each sample enumerated descendants of the spawned `cmd.exe` with a Toolhelp32 snapshot (`CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)`; parent IDs from `PROCESSENTRY32.th32ParentProcessID`), then read `Get-Process -Id <pid>` for `WorkingSet64`, `PrivateMemorySize64`, and `Threads.Count`. "Full tree" is the sum over all descendants plus the root; "host only" is the `DeepSeek Harness.exe` process. One authenticated readiness GET was made before sampling and closed with `KeepAlive=false`; no browser client was connected and the home was fresh, so these are idle boot-shell numbers. The user's app and reference host were never sampled.

| Cold run | Total WS sample 1 (B) | Sample 2 (B) | Sample 3 (B) | Run median (B) | Host-only WS samples (B) | Host-only median (B) |
|---|---:|---:|---:|---:|---|---:|
| cold-1 | 348,356,608 | 348,368,896 | 348,368,896 | 348,368,896 | 329,064,448 / 329,076,736 / 329,076,736 | 329,076,736 |
| cold-2 | 348,266,496 | 348,291,072 | 348,291,072 | 348,291,072 | 328,986,624 / 329,011,200 / 329,011,200 | 329,011,200 |
| cold-3 | 348,053,504 | 348,069,888 | 348,069,888 | 348,069,888 | 328,589,312 / 328,605,696 / 328,605,696 | 328,605,696 |

| Measure (n=9 samples) | Median (B) | MiB | Min–max (B) |
|---|---:|---:|---|
| Full tree working set (3 processes) | 348,291,072 | 332.16 | 348,053,504–348,368,896 |
| Host-only working set (`DeepSeek Harness.exe`) | 329,011,200 | 313.77 | 328,589,312–329,076,736 |
| `cmd.exe` working set | 8,822,784 | 8.41 | 8,802,304–8,986,624 |
| `conhost.exe` working set | 10,477,568 | 9.99 | 10,469,376–10,477,568 |
| Full tree private bytes | 297,959,424 | 284.16 | 297,361,408–298,070,016 |
| Host-only private bytes | 288,546,816 | 275.18 | 288,100,352–288,620,544 |

Process count was 3 in all 9 samples: `cmd.exe` (launcher), `conhost.exe` (console host created by the hidden launched `cmd.exe`), and `DeepSeek Harness.exe` (the bundled Electron 44.11.5 executable running with `ELECTRON_RUN_AS_NODE=1`). No `node.exe` child process appeared, and no Electron renderer process exists for this web-only host. Component medians are computed independently and need not add exactly to the total median (here they differ by 20,480 B); the full-tree row is the median of the nine per-sample sums. Working set counts shared pages in each process, so summing working sets can overstate unique physical memory; private bytes are shown separately. PSS/private working set was not measured.

## Built frontend assets

`frontend-dist/` is the prebuilt original frontend in this workspace (untracked; not rebuilt during this measurement). `UPSTREAM_FRONTEND.txt` states version 0.3.0-rc.4, commit `63fc956`, source installed upstream `app.asar`, and 97 original client plugins. `frontend-dist/boot.json` has 97 entries. There are no `.map` files in `frontend-dist/`.

| Scope | Files | Bytes | MiB |
|---|---:|---:|---:|
| `frontend-dist/` total | 226 | 33,378,869 | 31.83 |
| `frontend-dist/shell/` | 14 | 857,964 | 0.82 |
| `frontend-dist/plugins/` | 210 | 32,466,926 | 30.96 |
| shell + plugins | 224 | 33,324,890 | 31.78 |
| `frontend-dist/boot.json` + `UPSTREAM_FRONTEND.txt` | 2 | 53,979 | 0.05 |

`frontend-dist/plugins/@deepseek-ai/` contains 97 plugin directories. Plugin JavaScript: 170 files, 29,393,166 bytes (28.03 MiB), made up of 97 entry files named `client.js` plus 73 additional `client.*.js` chunks. All JavaScript in `frontend-dist/` (including `shell/assets/index-DhwETCdw.js`, 459,556 bytes): 171 files, 29,852,722 bytes (28.47 MiB). Non-JS assets include 9 `.webp` files (2,589,462 bytes), 23 `.woff2` fonts (445,496 bytes), 12 `.svg` files (210,143 bytes), 5 `.png` files (217,003 bytes), one `.css` file (4,242 bytes), 2 `.txt` files, and `boot.json`.

Largest JavaScript bundles, relative to `frontend-dist/`:

| Bytes | MiB | Path |
|---:|---:|---|
| 6,846,693 | 6.53 | `plugins/@deepseek-ai/dsh-client-ui-sidebar-documentpreview/client.pdf.js` |
| 5,606,710 | 5.35 | `plugins/@deepseek-ai/dsh-client-ui-sidebar-documentpreview/client.excel.js` |
| 1,653,642 | 1.58 | `plugins/@deepseek-ai/dsh-client-ui-primitives/client.js` |
| 1,449,959 | 1.38 | `plugins/@deepseek-ai/dsh-client-ui-sidebar-documentpreview/client.source-preview.js` |
| 1,263,535 | 1.21 | `plugins/@deepseek-ai/dsh-api-remotes/client.js` |
| 797,424 | 0.76 | `plugins/@deepseek-ai/dsh-client-ui-primitives/client.cpp.js` |
| 734,801 | 0.70 | `plugins/@deepseek-ai/dsh-client-ui-conversation/client.js` |
| 649,490 | 0.62 | `plugins/@deepseek-ai/dsh-client-ui-schedule/client.js` |
| 530,779 | 0.51 | `plugins/@deepseek-ai/dsh-client-ui-chat/client.js` |
| 516,569 | 0.49 | `plugins/@deepseek-ai/dsh-cordis-client-runner/client.js` |
| 513,166 | 0.49 | `plugins/@deepseek-ai/dsh-client-ui-sidebar-terminal/client.terminal.js` |
| 459,556 | 0.44 | `shell/assets/index-DhwETCdw.js` |

The earlier estimate in [DISCOVERY.md](DISCOVERY.md) of "111 client bundles (~13.8 MB)" is not reproduced by the files in `frontend-dist/`: measured here are 97 plugin directories, 97 `client.js` entry files plus 73 additional chunks (170 JS files, 29.39 MB), with a shell of 0.82 MiB. This report uses the measured filesystem values.

Exact frontend measurement commands:

```powershell
$fe = Get-ChildItem -LiteralPath frontend-dist -Recurse -Force -File
$fe.Count; ($fe | Measure-Object Length -Sum).Sum
foreach ($sub in 'shell','plugins') {
  $f = Get-ChildItem -LiteralPath (Join-Path 'frontend-dist' $sub) -Recurse -Force -File
  '{0}: files={1} bytes={2}' -f $sub, $f.Count, ($f | Measure-Object Length -Sum).Sum
}
$fe | Where-Object Extension -eq '.js' | Sort-Object Length -Descending | Select-Object -First 12 |
  ForEach-Object { "{0}`t{1}" -f $_.Length, $_.FullName.Substring((Resolve-Path frontend-dist).Path.Length + 1) }
(Get-ChildItem frontend-dist\plugins\@deepseek-ai -Directory).Count      # 97 plugin directories
(Get-Content frontend-dist\boot.json -Raw | ConvertFrom-Json).entries.Count  # 97 boot entries
```

## Not measured and limitations

- Original test baseline: not run. The full original test suite was skipped as out of scope (huge); no unit, snapshot, coverage, typecheck, lint, build, or install timing was measured. The Rust rewrite was not benchmarked here.
- `taskkill /T /F` cannot be used in this shell environment: it returned `ERROR: Access denied` on every host run and on a plain `cmd.exe` child control. Tree termination used `Stop-Process -Force` per PID instead; each run verified port 3998 closed and the tree empty.
- WMI/CIM is unavailable to this shell (`Access denied`, `0x80041003` for Win32_Processor, Win32_OperatingSystem, Win32_ComputerSystem), so parent PIDs came from Toolhelp32 instead and hardware facts from registry values and P/Invoke. CPU core count (as opposed to 6 logical processors), GPU, clock speed, and power/battery state were not recorded. Process command lines were not retrieved and were not used.
- The machine was live, not idle: 88% of physical memory was in use at the first snapshot (844.34 MiB available) and 74% at 00:46:37 (1,967.08 MiB available); the user's app (port 49874), reference host (port 3999), and this agent runtime were running throughout. No CPU affinity, priority change, or power-plan control was applied. Startup and memory numbers are one machine's observations, not controlled laboratory limits.
- "Cold" startup means a fresh empty `DSH_HOME` with warm OS file cache. The first probe run reached TCP accept at 13,349 ms (single observation, excluded from the median), the next probe at 7,002 ms, and the 3,810 ms / 4,606 ms medians follow an excluded fresh-home warm-up. A true cold-boot launch may be slower than 4.6 s.
- Startup ends at authenticated HTTP 200 boot HTML. Browser page load, script evaluation, plugin bundle fetching, hydration, first paint, and interactive readiness were not measured. The startup check included one authenticated GET and no browser connection.
- Idle memory covers only the fresh-home boot shell with no client connected and after readiness; working set (not PSS or private working set) is reported, and process working sets share pages. Memory under a loaded UI, sessions, tools, model requests, or Electron desktop mode was not measured.
- The running app on port 49874 and reference host on port 3999 were deliberately not measured; only their continued listening state was checked.
- Not measured: first-token/model latency, provider network traffic, disk I/O, installer/update time, desktop Electron GUI startup, real user profiles or credentials, profile installation time, system Node-based CLI startup, or any code build. The baseline host was launched via the bundled `dsh.cmd` only.
- Installed footprint is logical bytes for the install directory only; NTFS allocated size, compression, and deduplication were not inspected. Windows user data (`%USERPROFILE%\.dsh` etc.), caches, and installer registry entries are excluded.
- `pnpm install` output naming 472 workspace projects was reported by the lead and not found as a saved file in the workspace; 472 was independently corroborated as 471 non-root `package.json` files matching the workspace patterns plus the root package. No actual `pnpm install`, workspace list, or lockfile importer parse was performed for this report.
- `frontend-dist/` is an existing untracked artifact and was not rebuilt; its provenance is the text file shipped with it. The 111-bundle estimate in [DISCOVERY.md](DISCOVERY.md) could not be reproduced.

## Raw records and reproduction

Scratch artifacts (all under gitignored `.local/baseline/`, not part of the commit): per-run raw JSON in `runs/run-<home>-<yyyyMMdd-HHmmss>.json` (fields `tcpReadyMs`, `tokenSeenMs`, `httpReadyMs`, `httpStatus`, `httpBodyLength`, `httpHasBoot`, `samples[]` with per-process working set/private bytes, and `cleanup`); token-redacted host stdout/stderr in `logs/`; aggregate medians in `summary.json`; the harness script `measure-run.ps1`, aggregator `summarize.cjs`, and asar header reader `inspect-asar.cjs`. Raw run identifiers: `run-home-warmup-20261223-004439.json`, `run-home-cold-1-20261223-004502.json`, `run-home-cold-1-20261223-004548.json`, `run-home-cold-1-20261223-004554.json`, `run-home-cold-1-20261223-004601.json`, `run-home-cold-2-20261223-004515.json`, `run-home-cold-3-20261223-004528.json`. Fresh temporary homes `home-cold-1..3` and `home-warmup` contain only files generated by those host launches; nothing was copied from the user home.

Exact invocations (Windows PowerShell 5.1; direct script invocation was blocked by execution policy, so `powershell.exe -ExecutionPolicy Bypass -File` was used):

```powershell
$ps = "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe"
# warm-up only, excluded from medians
& $ps -NoProfile -ExecutionPolicy Bypass -File .\.local\baseline\measure-run.ps1 -HomeName home-warmup -Fresh -Samples 3 -SettleMs 2000 -SampleGapMs 2000
# three measured cold runs (fresh empty home each)
foreach ($i in 1..3) {
  & $ps -NoProfile -ExecutionPolicy Bypass -File .\.local\baseline\measure-run.ps1 -HomeName "home-cold-$i" -Fresh -Samples 3 -SettleMs 2000 -SampleGapMs 2000
}
# three measured warm runs (reuse the initialized home from cold-1; no memory sampling)
foreach ($i in 1..3) {
  & $ps -NoProfile -ExecutionPolicy Bypass -File .\.local\baseline\measure-run.ps1 -HomeName home-cold-1 -Samples 0
}
# aggregate medians (system Node v26.14.0)
& 'C:\Program Files\nodejs\node.exe' .local\baseline\summarize.cjs
```

The environment, footprint, and frontend commands used are the PowerShell snippets above together with `[Environment]::OSVersion`, `Get-ItemProperty` on the registry keys named in the environment table, `$PSVersionTable`, `git branch --show-current`, `git log -1 --oneline`, and `node --version`.
