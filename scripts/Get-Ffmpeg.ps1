# The pinned FFmpeg that ships with Kielbox: downloaded once, checked against its SHA-256 on
# every use, and unpacked fresh. Nothing is installed globally and nothing is run.
function Get-KielboxFfmpegPin([string]$RepositoryRoot) {
    $ffmpegPin = Get-Content -LiteralPath (Join-Path $RepositoryRoot 'scripts/ffmpeg-windows.env') -Raw | ConvertFrom-StringData
    foreach ($ffmpegKey in @('FFMPEG_VERSION', 'FFMPEG_COMMIT', 'FFMPEG_URL', 'FFMPEG_SHA256')) {
        if (-not $ffmpegPin[$ffmpegKey]) { throw "scripts/ffmpeg-windows.env has no $ffmpegKey" }
    }
    if ($ffmpegPin.FFMPEG_SHA256 -notmatch '^[0-9a-f]{64}$' -or $ffmpegPin.FFMPEG_URL -notmatch '^https://github\.com/') { throw 'The FFmpeg pin needs an https://github.com/ address and a SHA-256.' }
    return $ffmpegPin
}

# A folder holding ffmpeg.exe, ffprobe.exe, their DLLs, LICENSE and README.txt.
function Get-KielboxFfmpeg {
    param([Parameter(Mandatory = $true)][string]$RepositoryRoot)
    $ffmpegPin = Get-KielboxFfmpegPin $RepositoryRoot
    $ffmpegRoot = Join-Path $RepositoryRoot ".downloads/ffmpeg/$($ffmpegPin.FFMPEG_VERSION)"
    $ffmpegArchive = Join-Path $ffmpegRoot "$($ffmpegPin.FFMPEG_SHA256).zip"
    [IO.Directory]::CreateDirectory($ffmpegRoot) | Out-Null
    if (-not (Test-Path -LiteralPath $ffmpegArchive -PathType Leaf)) {
        $ffmpegPending = Join-Path $ffmpegRoot ('download-' + [Guid]::NewGuid().ToString('N') + '.zip')
        # The progress bar slows Windows PowerShell downloads many times over.
        $ProgressPreference = 'SilentlyContinue'
        Invoke-WebRequest -UseBasicParsing -Uri $ffmpegPin.FFMPEG_URL -OutFile $ffmpegPending
        if ((Get-FileHash -LiteralPath $ffmpegPending -Algorithm SHA256).Hash -ne $ffmpegPin.FFMPEG_SHA256) { throw "The FFmpeg download does not match its pinned checksum: $ffmpegPending" }
        [IO.File]::Move($ffmpegPending, $ffmpegArchive)
    }
    if ((Get-FileHash -LiteralPath $ffmpegArchive -Algorithm SHA256).Hash -ne $ffmpegPin.FFMPEG_SHA256) { throw "The cached FFmpeg archive failed its pinned checksum: $ffmpegArchive" }
    $ffmpegFolder = Join-Path $ffmpegRoot ('files-' + [Guid]::NewGuid().ToString('N'))
    [IO.Directory]::CreateDirectory($ffmpegFolder) | Out-Null
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $ffmpegZip = [IO.Compression.ZipFile]::OpenRead($ffmpegArchive)
    try {
        foreach ($ffmpegEntry in $ffmpegZip.Entries) {
            # By name only, so no path in the archive decides where a file goes. FFplay is not used.
            if ($ffmpegEntry.FullName -match '^[^/]+/bin/([A-Za-z0-9._-]+\.(?:exe|dll))$' -and $Matches[1] -ne 'ffplay.exe' -or $ffmpegEntry.FullName -match '^[^/]+/(LICENSE|README\.txt)$') {
                [IO.Compression.ZipFileExtensions]::ExtractToFile($ffmpegEntry, (Join-Path $ffmpegFolder $Matches[1]))
            }
        }
    } finally { $ffmpegZip.Dispose() }
    return $ffmpegFolder
}

# Every file to package from such a folder, by its path in the package.
function Get-KielboxFfmpegFiles([string]$FfmpegDirectory) {
    $ffmpegFiles = [ordered]@{}
    foreach ($ffmpegRequired in @('ffmpeg.exe', 'ffprobe.exe', 'LICENSE', 'README.txt')) {
        $ffmpegPath = Join-Path $FfmpegDirectory $ffmpegRequired
        if (-not (Test-Path -LiteralPath $ffmpegPath -PathType Leaf)) { throw "The FFmpeg folder has no ${ffmpegRequired}: $FfmpegDirectory" }
        $ffmpegFiles["ffmpeg/$ffmpegRequired"] = $ffmpegPath
    }
    foreach ($ffmpegLibrary in Get-ChildItem -LiteralPath $FfmpegDirectory -Filter '*.dll' -File | Sort-Object Name) {
        $ffmpegFiles["ffmpeg/$($ffmpegLibrary.Name)"] = $ffmpegLibrary.FullName
    }
    return $ffmpegFiles
}
