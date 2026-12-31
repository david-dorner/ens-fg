# Runs the mod without the game: xefg-bridge/test/frame_test.cpp presents a small scene through the test
# build of vulkan-1.dll (cargo feature "testhooks"), once per case below, and the logs say whether each
# frame generation really worked. Needs an NVIDIA RTX card and the third_party DLLs; the windows are
# beyond the screen's edge and never take the focus. Exit code 0 = passed.
#   -NoBuild: use what is built already   -Only A,B: these cases   -Save <folder>: copy the logs there
param([switch]$NoBuild, [string[]]$Only, [string]$Save)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$rust = Join-Path $root "target\testhooks\release\vulkan_1.dll"
$cpp = Join-Path $root "target\xefg-bridge\Release"
$stage = Join-Path $root "target\offscreen"
if (-not $NoBuild) {
    & (Join-Path $PSScriptRoot "build-bridge.ps1") -Test
    & cargo build --release --features testhooks --target-dir (Join-Path $root "target\testhooks") --manifest-path (Join-Path $root "Cargo.toml")
    if ($LASTEXITCODE -ne 0) { throw "building the test DLL failed" }
}

# "status: 120 frames from the game, N shown": 237 = 2x, 471 = 4x, 705 = 6x
$x2 = "status: 120 frames from the game, 237 shown, 119 with depth/motion, 119 without HUD"
$x4 = "status: 120 frames from the game, 471 shown, 119 with depth/motion, 119 without HUD"
$x6 = "status: 120 frames from the game, 705 shown, 119 with depth/motion, 119 without HUD"
# DLSS FG at 5x, 27 ms a frame: 230 game frames, about 900 generated images, the UI put right on every one
$uiAll = "FG-UI: released \(2[23]\d game frames looked at, (8[5-9]\d|9[0-3]\d) generated images done, 0 skipped, 0 not recognised\)"
# Lane: the cases of a lane run one after the other, the lanes side by side. All cases with FSR FG are in
# lane 1: two processes with FidelityFX swap-chains at the same time can block each other.
$cases = @(
    @{ Name = "cycle"; Lane = 1; Frames = 2600; Ini = "fg_backend=1", "fg_mode=4", "xess_fg_unlocker=1", "fg_test_cycle=200"
        Want = "FG: state rc=0 .*presented/frame=4", "FSR: generating \(frame 32", $x4, "TEST: XeSS FG -> FSR FG", "TEST: FSR FG -> XeSS FG", "TEST: DLSS FG -> XeSS FG", "TEST: XeSS FG -> DLSS FG" }
    @{ Name = "resize"; Lane = 1; Frames = 2400; Ini = "fg_backend=1", "fg_mode=2", "fg_test_cycle=200"; Env = @{ RESIZE = "130"; FLIP = "330" }
        Want = "FG: state rc=0 .*presented/frame=2", "FSR: generating \(frame 32", "XeSS FG output: .*VkFormat 64", "XeSS FG output: .*VkFormat 44", "XeFG result now 0" }
    @{ Name = "nodlss"; Lane = 1; Frames = 1400; Ini = "dlssg=0", "fg_backend=2", "fg_test_cycle=200"; Env = @{ OLDFIRST = "1"; RESIZE = "170" }
        Want = "FSR: generating \(frame 32", "status: 120 frames from the game, 23\d shown" }
    @{ Name = "threads"; Lane = 1; Frames = 1700; Ini = "fg_backend=3", "fg_mode=2", "fg_test_cycle=130"; Env = @{ WORKER = "1" }
        Want = "TEST: XeSS FG -> FSR FG", "TEST: XeSS FG -> DLSS FG", "TEST: XeSS FG -> Off"; Never = , "still in use after"; Out = "worker: \d{4,} submits" }
    @{ Name = "giveup"; Lane = 1; Frames = 600; Ini = , "fg_backend=2"; Env = @{ ENS_GIVE_UP = "300" }; Want = , "FSR: generating \(frame 32" }
    # the driver refuses a shader pipeline of FSR FG: the log names it, and the game goes on without
    @{ Name = "fsrfail"; Lane = 1; Uncounted = $true; Frames = 500; Ini = , "fg_backend=2"; Env = @{ ENS_FSR_FAIL = "1" }
        Want = "FSR:   it failed after", "FidelityFX Vulkan call: vkCreateComputePipelines .* -> -13"; Never = , "FSR: generating" }
    # the driver refuses FSR FG's descriptor pool until it is a 64th of the size (Intel Arc refuses the full one)
    @{ Name = "fsrpool"; Lane = 1; Frames = 700; Ini = , "fg_backend=2"; Env = @{ ENS_POOL_FAIL = "6"; RESIZE = "300" }
        Want = "FSR: the driver refused the descriptor pool .* 1/64 of it works", "FSR: generating \(frame 32" }
    # the driver scales every other swap-chain up to the window, as in the game's fullscreen
    @{ Name = "scaling"; Lane = 1; Frames = 1500; Ini = "fg_backend=2", "fg_test_cycle=310"; Env = @{ SCALING = "1"; RESIZE = "70" }
        Want = , "FSR: generating \(frame 32"; Out = "rebuilt \d\d times" }
    # the window is dragged to a screen with another scaling: nothing is shown while a swap-chain is made
    @{ Name = "drag"; Lane = 1; Frames = 900; Ini = , "fg_backend=2"; Env = @{ DRAG = "1"; RESIZE = "90" }
        Want = , "FSR: generating \(frame 32"; Out = "[1-9]\d* held back, 0 for too long, [1-9]\d* creates refused" }
    @{ Name = "dragdlss"; Lane = 3; Frames = 900; Ini = "fg_backend=1", "fg_mode=4"; Env = @{ DRAG = "1"; RESIZE = "90" }
        Want = , "FG: state rc=0 .*presented/frame=4"; Out = "held back, 0 for too long" }
    @{ Name = "dragxess"; Lane = 2; Frames = 900; Ini = "fg_backend=3", "fg_mode=2"; Env = @{ DRAG = "1"; RESIZE = "90" }
        Want = , "XeSS FG output"; Out = "held back, 0 for too long" }
    # the graphics card gives up while FSR FG's swap-chain is replaced by the next one of FSR FG;
    # and while XeSS FG takes the window over
    @{ Name = "lost"; Lane = 1; Uncounted = $true; Frames = 600; Ini = , "fg_backend=2"; Env = @{ ENS_LOST = "2"; RESIZE = "200" }
        Want = "the graphics device is lost", "VK_ERROR_DEVICE_LOST to the game"; Out = "told that the device is lost" }
    @{ Name = "lostxess"; Lane = 1; Uncounted = $true; Frames = 600; Ini = "fg_backend=1", "fg_test_cycle=100"; Env = @{ ENS_LOST = "xess" }
        Want = "-> XeSS FG", "the graphics device is lost", "VK_ERROR_DEVICE_LOST to the game"; Never = , "XeSS FG output"; Out = "told that the device is lost" }
    @{ Name = "xess6"; Lane = 2; Frames = 1000; Ini = "fg_backend=3", "fg_mode=6", "xess_fg_unlocker=1"; Want = "6x works", $x6 }
    @{ Name = "nounlock"; Lane = 2; Frames = 500; Ini = "fg_backend=3", "fg_mode=6", "xess_fg_unlocker=1"; Unlocker = "none"; Want = , $x2; Never = , "x works" }
    @{ Name = "wrongdll"; Lane = 3; Frames = 500; Ini = "fg_backend=3", "fg_mode=6", "xess_fg_unlocker=1"; Unlocker = "libxell.dll"; Want = "XeSS FG goes on without it", $x2; Never = , "x works" }
    @{ Name = "marker"; Lane = 3; Frames = 500; Ini = "fg_backend=3", "fg_mode=6", "xess_fg_unlocker=1"; Marker = $true; Want = '"XeSS FG Unlocker" is off now', $x2; Never = , "x works" }
    # another tool (OptiScaler) hands the mod itself out when the mod loads Windows' vulkan-1.dll
    @{ Name = "samename"; Lane = 2; Frames = 400; Ini = "fg_backend=1", "fg_mode=2"; Env = @{ SAMENAME = "1" }; Want = , "FG: state rc=0 .*presented/frame=2" }
    # OptiScaler + Kiln: Windows' vulkan-1.dll is in the process before the mod
    @{ Name = "winfirst"; Lane = 1; Frames = 2600; Ini = "fg_backend=1", "fg_mode=2", "fg_test_cycle=200"; Env = @{ WINFIRST = "1" }
        Want = "LOOKUP: Windows' vulkan-1.dll was loaded before", "FG: state rc=0 .*presented/frame=2", "FSR: generating \(frame 32", $x2, "TEST: FSR FG -> XeSS FG" }
    @{ Name = "off"; Lane = 2; Uncounted = $true; Frames = 300; Ini = , "frame_generation=0"; Never = "status: \d+ frames", "FSR: generating", "presented/frame=[2-6]" }
    @{ Name = "noxess"; Lane = 3; Frames = 300; Ini = "fg_backend=3", "xess=0"; Never = "status: \d+ frames", "XeFG: unlocker" }
    @{ Name = "limit"; Lane = 2; Frames = 650; Ini = "fg_backend=3", "fg_mode=2", "xefg_limit=120"; Want = $x2, "status: 600 .* 1(0\d|1\d|2[0-2])\.\d shown/s" }
    # 24 and 12 rendered frames per second: the bridge limits (below 50), not XeLL; also after changes of the frame generation
    @{ Name = "lowlimit"; Lane = 2; Frames = 260; Ini = "fg_backend=3", "fg_mode=3", "xefg_limit=72", "xess_fg_unlocker=1"
        Want = "frame limit 72/s, by the mod instead of XeLL", "status: 240 .* (69|7[0-3])\.\d shown/s" }
    @{ Name = "lowcycle"; Lane = 1; Frames = 900; Ini = "fg_backend=3", "fg_mode=4", "xefg_limit=48", "xess_fg_unlocker=1", "fg_test_cycle=150"
        Want = "frame limit 48/s, by the mod instead of XeLL", $x4, "TEST: XeSS FG -> DLSS FG", "TEST: Off -> XeSS FG" }
    @{ Name = "hdr"; Lane = 3; Frames = 700; Ini = "fg_backend=1", "fg_mode=3"; Mode = "hdr", "rgba"; Want = , "FG: state rc=0 .*presented/frame=3" }
    @{ Name = "paced"; Lane = 3; Frames = 260; Ini = "fg_backend=1", "fg_mode=5"; Mode = "hdr", "rgba"; Env = @{ FRAME_MS = "27" }
        Want = "presented/frame=5", $uiAll; Never = , "flip metering" }
    @{ Name = "metered"; Lane = 2; Frames = 260; Ini = "fg_backend=1", "fg_mode=5"; Mode = "hdr", "rgba"; Env = @{ FRAME_MS = "27"; ENS_METERING = "1" }
        Want = "presented/frame=5", "flip metering", $uiAll }
    @{ Name = "xesshdr"; Lane = 3; Frames = 500; Ini = "fg_backend=3", "fg_mode=2"; Mode = "hdr", "rgba"; Want = , $x2 }
    # DLSS 5 Neural Rendering (RTX 50 and newer): the program draws like the game (GAME=1); "change" compares
    # its last picture with the one without it
    @{ Name = "nrsdr"; Lane = 2; Frames = 300; Ini = "fg_backend=0", "neural_rendering=1"; Mode = "sdr", "none"; Env = @{ GAME = "1"; PAN = "2" }
        Want = "NR: DLSS 5 Neural Rendering runs: picture 1280x720 format 44", "NR: 120 pictures done, 0 without"; Out = "change: ([1-9]|0\.[1-9])" }
    @{ Name = "nrhdr"; Lane = 3; Frames = 300; Ini = "fg_backend=0", "neural_rendering=1"; Mode = "hdr", "none"; Env = @{ GAME = "1"; PAN = "2"; HALF = "1" }
        Want = "NR: DLSS 5 Neural Rendering runs: picture 1280x720 format 97, depth 640x360", "NR: 120 pictures done, 0 without"; Out = "change: ([1-9]|0\.[1-9])" }
    # nothing of the network shown: the picture is the game's own
    @{ Name = "nrzero"; Lane = 2; Frames = 200; Ini = "fg_backend=0", "neural_rendering=1", "nr_intensity=0"; Mode = "hdr", "none"; Env = @{ GAME = "1" }
        Want = , "NR: 120 pictures done"; Out = "change: 0\.\d+ of 1023, at most [01]\b" }
    @{ Name = "nroff"; Lane = 3; Frames = 200; Ini = , "fg_backend=0"; Mode = "hdr", "none"; Env = @{ GAME = "1" }; Never = , "NR: "; Out = "change: 0\.\d+ of 1023, at most [01]\b" }
    # with every frame generation, which gets the reworked picture without UI
    @{ Name = "nrfg"; Lane = 1; Frames = 1500; Ini = "fg_backend=1", "fg_mode=2", "fg_test_cycle=200", "neural_rendering=1"; Mode = "sdr", "none"; Env = @{ GAME = "1"; RESIZE = "330"; FLIP = "710" }
        Want = "NR: DLSS 5 Neural Rendering runs", "SDR: hud-less image copied", "FG: state rc=0 .*presented/frame=2", "FSR: generating \(frame 32", "hud-less target .* format 64" }
    # a game resolution below the screen's where the driver cannot scale (Intel Arc): the game stretches a smaller
    # picture into the swap-chain image itself. "stretched" compares our image without UI with the same blit
    @{ Name = "ownsdr"; Lane = 2; Frames = 500; Ini = "fg_backend=1", "fg_mode=2"; Mode = "sdr", "none"; Env = @{ GAME = "1"; STANDIN = "1" }
        Want = "the game stretches its picture itself: 1280x720 format 44 -> swap-chain 1920x1120", "FG: state rc=0 .*presented/frame=2"; Out = "stretched: 1920x1120, off by 0\.00, at most 0, 0 in the bars" }
    @{ Name = "ownhdr"; Lane = 3; Frames = 500; Ini = "fg_backend=3", "fg_mode=2"; Mode = "hdr", "none"; Env = @{ GAME = "1"; STANDIN = "1" }
        Want = "the game stretches its picture itself: 1280x720 format 64 -> swap-chain 1920x1120", $x2; Out = "stretched: 1920x1120, off by 0\.\d+, at most [0-2], 0 in the bars" }
    # DLSS FG in HDR gets the UI image as well
    @{ Name = "ownui"; Lane = 3; Frames = 400; Ini = "fg_backend=1", "fg_mode=2"; Mode = "hdr", "none"; Env = @{ GAME = "1"; STANDIN = "1" }
        Want = "UI image is stretched too: 1280x720 -> 1920x1120", "hud-less . UI tagged .1920x1120.*UI usage 0x1d", "FG: state rc=0 .*presented/frame=2"; Out = "stretched UI: at most [0-2] off, not empty" }
    # and a game resolution above the screen's
    @{ Name = "ownbigsdr"; Lane = 2; Frames = 500; Ini = "fg_backend=3", "fg_mode=2"; Mode = "sdr", "none"; Env = @{ GAME = "1"; STANDIN = "2" }
        Want = "the game stretches its picture itself: 1280x720 format 44 -> swap-chain 768x472", $x2; Out = "stretched: 768x472, off by 0\.00, at most 0, 0 in the bars" }
    @{ Name = "ownbighdr"; Lane = 3; Frames = 500; Ini = "fg_backend=1", "fg_mode=2"; Mode = "hdr", "none"; Env = @{ GAME = "1"; STANDIN = "2" }
        Want = "the game stretches its picture itself: 1280x720 format 64 -> swap-chain 768x472", "FG: state rc=0 .*presented/frame=2"; Out = "stretched: 768x472, off by 0\.\d+, at most [0-2], 0 in the bars" }
    @{ Name = "owncycle"; Lane = 1; Frames = 2600; Ini = "fg_backend=1", "fg_mode=2", "fg_test_cycle=200"; Mode = "sdr", "none"; Env = @{ GAME = "1"; STANDIN = "1"; RESIZE = "170"; FLIP = "650" }
        Want = "FG: state rc=0 .*presented/frame=2", "FSR: generating \(frame 32", "XeSS FG output: .*VkFormat 64", "XeSS FG output: .*VkFormat 44", "stretches its picture itself: .* format 64", "stretches its picture itself: .* format 44" }
    @{ Name = "ownnr"; Lane = 1; Frames = 500; Ini = "fg_backend=3", "fg_mode=2", "neural_rendering=1"; Mode = "sdr", "none"; Env = @{ GAME = "1"; STANDIN = "1"; PAN = "2" }
        Want = "NR: DLSS 5 Neural Rendering runs: picture 1280x720 format 44", "NR: 120 pictures done, 0 without", $x2; Out = "stretched: 1920x1120, off by ([1-9]|0\.[1-9]).* 0 in the bars" }
    @{ Name = "ownnrhdr"; Lane = 2; Frames = 500; Ini = "fg_backend=1", "fg_mode=2", "neural_rendering=1"; Mode = "hdr", "none"; Env = @{ GAME = "1"; STANDIN = "1"; PAN = "2"; HALF = "1" }
        Want = "NR: DLSS 5 Neural Rendering runs: picture 1280x720 format 97", "NR: 120 pictures done, 0 without", "FG: state rc=0 .*presented/frame=2"; Out = "stretched: 1920x1120, off by ([1-9]|0\.[1-9]).* 0 in the bars" }
    @{ Name = "bridge"; Lane = 1; Exe = "present_test.exe"; Args = "10de 1 160 1 hdr,flip"; Ini = "fg_backend=3", "fg_mode=4", "xess_fg_unlocker=1", "fg_test_cycle=160"; Out = "all steps passed" }
)
# in every case but "off"; the summary counts the frames whoever showed them
$want = , "SUMMARY: \d{3,} frames"
$never = "panic", "CRASH [^G]", "PANIC"
if ($Only) {
    # with "powershell -File" a list arrives as one string
    $names = @($Only -split "," | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    $known = @($cases | ForEach-Object { $_.Name })
    $unknown = @($names | Where-Object { $known -notcontains $_ })
    if ($unknown -or -not $names) { throw "no such case: $($unknown -join ', '). There are: $($known -join ', ')" }
    $cases = @($cases | Where-Object { $names -contains $_.Name })
}

function Start-Case($c) {
    $game = Join-Path $stage $c.Name
    $mod = Join-Path $game "Mods\EnshroudedFrameGen"
    New-Item -ItemType Directory -Path $mod -Force | Out-Null
    Get-ChildItem $mod -File | Where-Object { $_.Name -like "ens-fg*" -or $_.Name -like "MFGUnlocker*" } | Remove-Item -Force
    Get-ChildItem (Join-Path $root "third_party") -Filter *.dll | Where-Object { $_.Name -notlike "MFGUnlocker*" } | ForEach-Object {
        $to = Join-Path $mod $_.Name
        if (-not (Test-Path $to) -or (Get-Item $to).Length -ne $_.Length) { Copy-Item -LiteralPath $_.FullName $to }
    }
    Copy-Item (Join-Path $bin "vulkan-1.dll"), (Join-Path $bin "*_test.exe") $game
    Copy-Item (Join-Path $bin "ensxefg_bridge.dll") $mod
    $unlocker = if ($c.Unlocker) { $c.Unlocker } else { "MFGUnlocker.integration.dll" }
    if ($unlocker -ne "none") { Copy-Item (Join-Path $root "third_party\$unlocker") (Join-Path $mod "MFGUnlocker.dll") }
    Set-Content -Path (Join-Path $mod "ens-fg.ini") -Encoding ASCII -Value (@("verbose=0", "ignore_crash_guard=1") + $c.Ini)
    if ($c.Marker) { Set-Content -Path (Join-Path $mod "ens-fg.xess-unlocker-check") -Encoding ASCII -Value "" }
    $exe = if ($c.Exe) { $c.Exe } else { "frame_test.exe" }
    $mode = if ($c.Mode) { $c.Mode } else { "sdr", "hud" }
    $rest = if ($c.Args) { $c.Args } else { '"' + (Join-Path $game "last.bmp") + '" ' + "$($mode[0]) $($mode[1]) $($c.Frames)" }
    $i = New-Object System.Diagnostics.ProcessStartInfo
    $i.FileName = Join-Path $game $exe
    $i.Arguments = "`"$game`" $rest"
    $i.WorkingDirectory = $game
    $i.UseShellExecute = $false
    $i.CreateNoWindow = $true
    $i.RedirectStandardOutput = $true
    foreach ($k in "RESIZE", "FLIP", "OLDFIRST", "WORKER", "SHOTS", "ENS_GIVE_UP", "FRAME_MS", "ENS_METERING", "ENS_LOST", "SCALING", "DRAG", "SAMENAME", "WINFIRST", "ENS_FSR_FAIL", "GAME", "HALF", "PAN", "MVX", "PIC", "ENS_POOL_FAIL", "STANDIN") { $i.EnvironmentVariables.Remove($k) }
    if ($c.Env) { foreach ($k in $c.Env.Keys) { $i.EnvironmentVariables[$k] = $c.Env[$k] } }
    $c.Process = [System.Diagnostics.Process]::Start($i)
    $c.Text = $c.Process.StandardOutput.ReadToEndAsync()
    $c.Until = (Get-Date).AddSeconds(120)
}

function Test-Case($c) {
    $log = Join-Path $stage "$($c.Name)\Mods\EnshroudedFrameGen\ens-fg.log"
    $out = $c.Text.Result
    $lines = @(if (Test-Path $log) { Get-Content $log -Encoding UTF8 | Where-Object { $_ -notmatch "\] SL\[" } })
    $bad = @()
    if ($c.Late) { $bad += "still running after 120 s, stopped" } elseif ($c.Process.ExitCode -ne 0) { $bad += "exit code $($c.Process.ExitCode): $(($out.Trim() -split "`n")[-1])" }
    if (-not $lines) { $bad += "no log" }
    foreach ($w in @($c.Want) + @(if (-not $c.Uncounted) { $want })) { if ($w -and -not ($lines -match $w)) { $bad += "missing: $w" } }
    foreach ($w in @($c.Never) + $never) { if ($w) { foreach ($l in @($lines -cmatch $w)) { $bad += "not expected: $l" } } }
    if ($c.Out -and $out -notmatch $c.Out) { $bad += "missing in the output: $($c.Out)" }
    if ($Save) {
        New-Item -ItemType Directory -Path $Save -Force | Out-Null
        Set-Content -Path (Join-Path $Save "$($c.Name).log") -Encoding UTF8 -Value $lines
        Set-Content -Path (Join-Path $Save "$($c.Name).txt") -Encoding UTF8 -Value $out
    }
    $secs = [int]($c.Process.ExitTime - $c.Process.StartTime).TotalSeconds
    if ($bad) { Write-Host "FAILED  $($c.Name) ($secs s)"; $bad | Select-Object -First 8 | ForEach-Object { Write-Host "        $_" } } else { Write-Host "ok      $($c.Name) ($secs s)" }
    return -not $bad
}

# the binaries as they are now: a build may run while the test does
$bin = Join-Path $stage "bin"
New-Item -ItemType Directory -Path $bin -Force | Out-Null
Copy-Item $rust (Join-Path $bin "vulkan-1.dll")
Copy-Item (Join-Path $cpp "ensxefg_bridge.dll"), (Join-Path $cpp "frame_test.exe"), (Join-Path $cpp "present_test.exe") $bin

$left = [System.Collections.ArrayList]@($cases)
$running = @{}
$failed = 0
# side by side the programs compete for the graphics card, and XeSS FG drops images when it is late:
# a case that failed counts only if it fails again on its own
$again = @()
try {
    while ($left.Count -or $running.Count) {
        foreach ($c in @($left)) {
            if (-not $running.ContainsKey($c.Lane)) { $left.Remove($c); Start-Case $c; $running[$c.Lane] = $c }
        }
        Start-Sleep -Milliseconds 200
        foreach ($lane in @($running.Keys)) {
            $c = $running[$lane]
            if (-not $c.Process.HasExited -and (Get-Date) -gt $c.Until) { $c.Late = $true; $c.Process.Kill(); $c.Process.WaitForExit() }
            if ($c.Process.HasExited) { $running.Remove($lane); if (-not (Test-Case $c)) { $again += $c } }
        }
    }
    foreach ($c in $again) {
        Write-Host "again, alone: $($c.Name)"
        if ($Save) { "log", "txt" | ForEach-Object { Move-Item -Force (Join-Path $Save "$($c.Name).$_") (Join-Path $Save "$($c.Name).first.$_") } }
        $c.Late = $false
        Start-Case $c
        $running["alone"] = $c
        while (-not $c.Process.HasExited -and (Get-Date) -lt $c.Until) { Start-Sleep -Milliseconds 200 }
        if (-not $c.Process.HasExited) { $c.Late = $true; $c.Process.Kill(); $c.Process.WaitForExit() }
        if (-not (Test-Case $c)) { $failed++ }
    }
} finally {
    foreach ($c in $running.Values) { if (-not $c.Process.HasExited) { $c.Process.Kill() } }
}
if ($failed) { Write-Host "off-screen test FAILED ($failed of $($cases.Count))"; exit 1 }
Write-Host "off-screen test passed ($($cases.Count) cases)"
exit 0
