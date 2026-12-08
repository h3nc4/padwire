# Installs padwire-receiver.exe as a SYSTEM startup task that accepts the sender at one address, then the sender on that screen.
# Run it elevated. It downloads and checks the release it names unless the files sit beside it or -Offline is given.
[CmdletBinding(DefaultParameterSetName = 'Install')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Install')][string]$Screen,
    [Parameter(Mandatory, ParameterSetName = 'Uninstall')][switch]$Uninstall,
    [Parameter(ParameterSetName = 'Install')][ValidateSet('x360', 'ds4')][string]$Pad = 'x360',
    [Parameter(ParameterSetName = 'Install')][string]$Exe,
    [Parameter(ParameterSetName = 'Install')][string]$Ipk,
    [Parameter(ParameterSetName = 'Install')][switch]$Offline,
    [Parameter(ParameterSetName = 'Install')][string]$ReleaseUrl,
    [Parameter(ParameterSetName = 'Install')][string]$PcAddress,
    [Parameter(ParameterSetName = 'Install')][string]$ScreenHostKey,
    [Parameter(ParameterSetName = 'Install')][Security.SecureString]$Passphrase,
    [Parameter(ParameterSetName = 'Install')][switch]$NewKey,
    [Parameter(ParameterSetName = 'Install')][ValidateRange(1, 65535)][int]$Port = 47400,
    [Parameter(ParameterSetName = 'Install')][switch]$DomainProfile,
    [Parameter(ParameterSetName = 'Uninstall')][switch]$KeepPsk,
    [switch]$ReceiverOnly,
    [string]$Name = 'padwire receiver',
    [string]$InstallDir = (Join-Path $env:ProgramFiles 'padwire'),
    [string]$DataDir = (Join-Path $env:ProgramData 'padwire'),
    [string]$TvDir = (Join-Path $env:LOCALAPPDATA 'padwire\tv')
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Set-StrictMode -Version 3

# The release step writes the version here, and a copy from the source tree names none.
$releaseVersion = '@VERSION@'
$releaseKey = '3BC15CA502A834A6927527DA6B8614EABCBC4AA4'
$onWindows = ($PSVersionTable.PSEdition -eq 'Desktop') -or $IsWindows

# Quotes each argument the way CommandLineToArgvW splits them again, since Windows PowerShell 5.1 drops the quotes inside one.
function Join-Argument([string[]]$Arguments) {
    $quoted = foreach ($a in $Arguments) {
        if ($a -ne '' -and $a -notmatch '[\s"]') { $a }
        else { '"' + ($a -replace '(\\*)"', '$1$1\"' -replace '(\\+)$', '$1$1') + '"' }
    }
    return $quoted -join ' '
}

# Runs a program with these bytes on its stdin, which keeps a secret off every command line, and prints its stderr as a warning.
# Every stream goes through a file this user alone may read, since ssh for Windows never exits when one of them is a pipe.
function Invoke-Tool([string]$FilePath, [string[]]$Arguments, [byte[]]$InputBytes = @(), [hashtable]$Environment = @{}) {
    $base = Join-Path ([IO.Path]::GetTempPath()) ('padwire-' + [guid]::NewGuid())
    $files = @("$base.in", "$base.out", "$base.err")
    $saved = @{}
    try {
        foreach ($f in $files) { Initialize-SecretFile $f }
        [IO.File]::WriteAllBytes($files[0], $InputBytes)
        foreach ($k in $Environment.Keys) { $saved[$k] = [Environment]::GetEnvironmentVariable($k); [Environment]::SetEnvironmentVariable($k, $Environment[$k]) }
        $exe = (Get-Command $FilePath -CommandType Application | Select-Object -First 1).Source
        $proc = Start-Process -FilePath $exe -ArgumentList (Join-Argument $Arguments) -NoNewWindow -PassThru `
            -RedirectStandardInput $files[0] -RedirectStandardOutput $files[1] -RedirectStandardError $files[2]
        # Windows PowerShell 5.1 reports no exit code for a process whose handle it never opened.
        $null = $proc.Handle
        # ssh's ConnectTimeout ends at the TCP connect, and a key exchange that stalls after it would hang the install.
        if (-not $proc.WaitForExit(300000)) {
            $proc.Kill()
            throw "$FilePath gave no answer in 300 s"
        }
        $err = [IO.File]::ReadAllText($files[2]).Trim()
        if ($err) { Write-Warning "${FilePath}: $err" }
        return [pscustomobject]@{ ExitCode = $proc.ExitCode; Out = [IO.File]::ReadAllText($files[1]).Trim() }
    }
    finally {
        foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k]) }
        foreach ($f in $files) { if (Test-Path -LiteralPath $f) { Remove-Item -Force -LiteralPath $f } }
    }
}

function Get-Digest([string]$Algorithm, [byte[]]$Bytes) {
    $hash = [Security.Cryptography.HashAlgorithm]::Create($Algorithm)
    try { return [BitConverter]::ToString($hash.ComputeHash($Bytes)).Replace('-', '').ToLowerInvariant() }
    finally { $hash.Dispose() }
}

# Leaves a file of no bytes that this user alone may read, before any secret goes into it.
function Initialize-SecretFile([string]$Path, [switch]$Executable) {
    [IO.File]::WriteAllBytes($Path, [byte[]]@())
    if (($PSVersionTable.PSEdition -eq 'Desktop') -or $IsWindows) {
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        & icacls.exe $Path /inheritance:r /grant:r "*${sid}:(F)" | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "icacls could not restrict $Path" }
    }
    elseif ($Executable) { [IO.File]::SetUnixFileMode($Path, [IO.UnixFileMode]'UserRead, UserWrite, UserExecute') }
    else { [IO.File]::SetUnixFileMode($Path, [IO.UnixFileMode]'UserRead, UserWrite') }
}

# Fetches the Developer Mode key from Key Server and leaves it decrypted at KeyPath, readable by this user alone.
function Get-ScreenKey([string]$TvHost, [string]$KeyPath, [Security.SecureString]$Passphrase) {
    $onWindows = ($PSVersionTable.PSEdition -eq 'Desktop') -or $IsWindows
    $part = "$KeyPath.part"
    $askpass = if ($onWindows) { "$KeyPath.askpass.cmd" } else { "$KeyPath.askpass" }
    if (-not $Passphrase) { $Passphrase = Read-Host -AsSecureString 'Key Server passphrase, the 6 letters and digits the Developer Mode app shows' }
    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($Passphrase)
    try { $pass = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr).Trim() }
    finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }
    if ($pass -cnotmatch '^[0-9A-Za-z]{6}$') { throw 'the passphrase is the 6 letters and digits the Developer Mode app shows' }

    $urlHost = if ($TvHost.Contains(':')) { "[$TvHost]" } else { $TvHost }
    $url = "http://${urlHost}:9991/webos_rsa"
    try {
        try { $response = Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 15 }
        catch { throw "no key at $url, is Key Server on? $($_.Exception.Message)" }
        $body = $response.RawContentStream.ToArray()
        if ([Text.Encoding]::ASCII.GetString($body) -notmatch '^-----BEGIN [A-Z ]+ PRIVATE KEY-----') {
            throw "$url did not serve a PEM private key"
        }
        Initialize-SecretFile $part
        [IO.File]::WriteAllBytes($part, $body)

        # ssh-keygen reads a passphrase from the console rather than from stdin. The askpass helper prints the stdin line to it.
        Initialize-SecretFile $askpass -Executable
        if ($onWindows) { [IO.File]::WriteAllText($askpass, "@echo off`r`nset /p p=`r`necho(%p%`r`n") }
        else { [IO.File]::WriteAllText($askpass, "#!/bin/sh`nexec head -n 1`n") }
        $askEnv = @{ SSH_ASKPASS = $askpass; SSH_ASKPASS_REQUIRE = 'force' }
        # OpenSSH before 8.4 ignores SSH_ASKPASS_REQUIRE and calls askpass only with DISPLAY set.
        if (-not $env:DISPLAY) { $askEnv['DISPLAY'] = ':0' }
        $result = Invoke-Tool -FilePath ssh-keygen -Arguments @('-q', '-p', '-N', '', '-f', $part) -InputBytes ([Text.Encoding]::ASCII.GetBytes("$pass`n")) -Environment $askEnv
        $pass = $null
        if ($result.ExitCode -ne 0) { throw "wrong passphrase, or ssh-keygen could not read the key, as printed above" }
        Move-Item -Force -LiteralPath $part -Destination $KeyPath
    }
    finally {
        foreach ($f in @($part, $askpass)) { if (Test-Path -LiteralPath $f) { Remove-Item -Force -LiteralPath $f } }
    }
}

function Invoke-Screen([string]$StateDir, [string]$Command, [string]$Text = '') {
    $bytes = [Text.Encoding]::UTF8.GetBytes(($Text -replace "`r", ''))
    return Invoke-Tool -FilePath ssh -Arguments @('-F', (Join-Path $StateDir 'ssh_config'), 'tv', $Command) -InputBytes $bytes
}

# Prints the replies of one luna-send-pub -i call up to a final one, since the call itself never ends.
$remoteLuna = @'
luna() {
	d=$(mktemp -d)
	mkfifo "$d/out"
	luna-send-pub -i "luna://$1" "$2" </dev/zero >"$d/out" 2>&1 &
	pid=$!
	(sleep 120 & s=$!; trap 'kill $s' TERM; wait $s; kill $pid) >/dev/null 2>&1 </dev/null &
	dog=$!
	rc=1
	while IFS= read -r line; do
		case $line in
		*'"returnValue":false'* | *'install failed'* | *FAILED*) echo "$line"; break ;;
		*"\"state\":\"$3\""*) rc=0; break ;;
		esac
	done <"$d/out"
	kill "$pid" "$dog" 2>/dev/null
	wait "$pid" 2>/dev/null
	rm -rf "$d"
	[ "$rc" = 0 ] || echo "luna://$1 ended before the state $3"
	return "$rc"
}
'@

# The installer replaces the files but leaves a running sender on the old binary, so it has to exit first.
$remoteStop = @'
running() { ps -ef | grep -E '[p]adwire-(service|sender)' | grep -qv defunct; }
stop_sender() {
	[ -d "$1" ] && running || return 0
	touch "$1/stop"
	i=0
	while running; do
		i=$((i + 1))
		[ "$i" -le 10 ] || { echo "the running sender did not exit within 10 s of its stop file"; return 1; }
		sleep 1
	done
}
'@

# Checks the upload against the hashes this PC verified, stops a running sender and installs the package.
$remoteInstall = $remoteLuna + "`n" + $remoteStop + "`n" + @'
ipk=$1
data=/media/developer/apps/var/lib/com.h3nc4.padwire
trap 'rm -f "$ipk"' EXIT
if command -v sha256sum >/dev/null; then want=$2 got=$(sha256sum "$ipk"); else want=$3 got=$(md5sum "$ipk"); fi
if [ "${got%% *}" != "$want" ]; then echo "the uploaded package does not match its hash"; exit 1; fi
stop_sender "$data" || exit 1
luna com.webos.appInstallService/dev/install "{\"id\":\"com.h3nc4.padwire\",\"ipkUrl\":\"$ipk\",\"subscribe\":true}" installed || exit 1
# The app's folder stays root-owned and 0755 until the next boot, and the sender shares the shell's group, which lets it log here.
mkdir -p "$data" && chmod 770 "$data"
'@

# Cancels the boot activity, stops the sender, removes the package, then the folder of the key, the receiver address and the logs.
$remoteRemove = $remoteStop + "`n" + @'
dir=/media/developer/apps/usr/palm/applications/com.h3nc4.padwire
data=/media/developer/apps/var/lib/com.h3nc4.padwire
if ! [ -d "$dir" ]; then rm -rf "$data"; [ ! -e "$data" ]; exit; fi
luna-send-pub -n 1 -w 6000 luna://com.h3nc4.padwire.boot/unregister '{}' </dev/zero >/dev/null
stop_sender "$data" || exit 1
d=$(mktemp -d)
mkfifo "$d/out"
luna-send-pub -i luna://com.webos.appInstallService/dev/remove '{"id":"com.h3nc4.padwire","subscribe":true}' </dev/zero >"$d/out" 2>&1 &
pid=$!
(sleep 120 & s=$!; trap 'kill $s' TERM; wait $s; kill $pid) >/dev/null 2>&1 </dev/null &
dog=$!
rc=1
while IFS= read -r line; do
	case $line in
	*'"returnValue":false'* | *FAILED* | *failed*) echo "$line"; break ;;
	*'"state":"removed"'*) rc=0; break ;;
	esac
done <"$d/out"
kill "$pid" "$dog" 2>/dev/null
wait "$pid" 2>/dev/null
rm -rf "$d"
[ "$rc" = 0 ] || { echo "the package is still installed"; exit 1; }
rm -rf "$data"
[ ! -e "$data" ]
'@

# Sets up the screen in Developer Mode at Screen. A key and host key already in StateDir are used again.
function Install-Screen {
    param(
        [string]$Screen, [string]$StateDir, [string]$Ipk, [string]$Psk, [string]$Receiver,
        [string]$HostKey, [Security.SecureString]$Passphrase
    )
    $data = '/media/developer/apps/var/lib/com.h3nc4.padwire'
    $key = Join-Path $StateDir 'key'
    $known = Join-Path $StateDir 'known_hosts'
    $config = Join-Path $StateDir 'ssh_config'

    if ((Test-Path -LiteralPath $known) -and (Invoke-Tool 'ssh-keygen' @('-F', "[$Screen]:9922", '-f', $known)).ExitCode -eq 0) {
        "using the host key of $Screen recorded in $known"
    }
    else {
        # A login with no method records the host key and offers no identity. ssh-keyscan for Windows can hang with no answer.
        $scanned = Join-Path $StateDir 'known_hosts.new'
        Remove-Item -LiteralPath $scanned -Force -ErrorAction SilentlyContinue
        $null = Invoke-Tool -FilePath ssh -Arguments @('-F', 'none', '-p', '9922', '-o', 'BatchMode=yes', '-o', 'ConnectTimeout=10',
            '-o', 'StrictHostKeyChecking=accept-new', '-o', "UserKnownHostsFile=`"$($scanned -replace '\\', '/')`"", '-o', 'HostKeyAlgorithms=+ssh-rsa', '-o', 'LogLevel=QUIET',
            '-o', 'PreferredAuthentications=none', '-o', 'PubkeyAuthentication=no', "prisoner@$Screen", 'true')
        if (-not (Test-Path -LiteralPath $scanned) -or (Get-Item -LiteralPath $scanned).Length -eq 0) {
            throw "no SSH host key from ${Screen}:9922, is Dev Mode Status on?"
        }
        $prints = @((Invoke-Tool 'ssh-keygen' @('-l', '-f', $scanned)).Out -split "`r?`n" | ForEach-Object { ($_ -split ' ')[1] })
        "the screen at $Screen offers the host key $($prints -join ', ')"
        if ($HostKey) {
            if ($prints -notcontains $HostKey) { Remove-Item -LiteralPath $scanned; throw "-ScreenHostKey $HostKey is not among them" }
        }
        elseif ((Read-Host 'Type yes if this is your screen and nobody else could answer on its address') -ne 'yes') {
            Remove-Item -LiteralPath $scanned
            throw 'host key not accepted, nothing was changed on the screen'
        }
        [IO.File]::AppendAllText($known, [IO.File]::ReadAllText($scanned))
        Remove-Item -LiteralPath $scanned
        "recorded the host key in $known"
    }

    # PowerShell before 7.3 strips the quotes around a path inside -o. The paths go in a config file instead.
    $quote = { param($p) '"' + ($p -replace '\\', '/' -replace '%', '%%') + '"' }
    $lines = @(
        'Host tv', "  HostName $Screen", '  Port 9922', '  User prisoner',
        "  IdentityFile $(& $quote $key)", '  IdentitiesOnly yes',
        "  UserKnownHostsFile $(& $quote $known)", '  StrictHostKeyChecking yes',
        '  HostKeyAlgorithms +ssh-rsa', '  PubkeyAcceptedKeyTypes +ssh-rsa',
        '  BatchMode yes', '  ConnectTimeout 10', '  LogLevel ERROR'
    )
    [IO.File]::WriteAllText($config, ($lines -join "`n") + "`n")

    $login = $null
    if (Test-Path -LiteralPath $key) { $login = Invoke-Screen $StateDir 'id -un' }
    if ($null -ne $login -and $login.ExitCode -eq 0) { "logged in to the screen with the key in $key" }
    else {
        Get-ScreenKey -TvHost $Screen -KeyPath $key -Passphrase $Passphrase
        $login = Invoke-Screen $StateDir 'id -un'
        if ($login.ExitCode -ne 0) { throw "ssh to prisoner@${Screen}:9922 failed, as printed above" }
        "fetched the screen's key into $key"
    }

    $bytes = [IO.File]::ReadAllBytes($Ipk)
    $remote = '/media/developer/temp/' + (Split-Path -Leaf $Ipk)
    $null = Invoke-Screen $StateDir 'mkdir -p /media/developer/temp'
    $copy = Invoke-Tool 'scp' @('-q', '-F', $config, $Ipk, "tv:$remote")
    if ($copy.ExitCode -ne 0) { throw "scp of $Ipk to the screen failed, as printed above" }
    $result = Invoke-Screen -StateDir $StateDir -Command "tr -d '\r' | sh -s $remote $(Get-Digest 'SHA256' $bytes) $(Get-Digest 'MD5' $bytes)" -Text $remoteInstall
    if ($result.ExitCode -ne 0) { throw "the screen did not install $(Split-Path -Leaf $Ipk): $($result.Out)" }
    "installed $(Split-Path -Leaf $Ipk) on the screen"

    # The key goes over stdin alone, and printf is a builtin. webOS's devmode.sh makes the file 0777 again at every boot.
    $result = Invoke-Screen -StateDir $StateDir -Command "umask 077 && k=`$(tr -d '[:space:]') && [ `${#k} = 64 ] && printf '%s\n' `$k >$data/psk.new && chmod 640 $data/psk.new && mv -f $data/psk.new $data/psk" -Text "$Psk`n"
    if ($result.ExitCode -ne 0) { throw "could not write the key on the screen, as printed above" }
    $result = Invoke-Screen -StateDir $StateDir -Command "umask 022 && r=`$(tr -d '[:space:]') && [ -n `$r ] && printf '%s\n' `$r >$data/receiver.new && mv -f $data/receiver.new $data/receiver" -Text "$Receiver`n"
    if ($result.ExitCode -ne 0) { throw "could not write the receiver address on the screen, as printed above" }
    "wrote the key and the receiver address $Receiver on the screen"

    # luna-send-pub exits without a reply when its stdin is closed, so /dev/zero holds it open.
    $result = Invoke-Screen $StateDir "luna-send-pub -n 1 -w 6000 luna://com.h3nc4.padwire.boot/register '{}' </dev/zero"
    if ($result.Out -notmatch '"returnValue":\s*true') { throw "the boot hook did not register its activity: $($result.Out)" }
    'registered the activity that starts the sender at every boot'
    $null = Invoke-Screen $StateDir "luna-send-pub -n 1 -w 3000 luna://com.h3nc4.padwire.service/start '{}' </dev/zero"
    $result = Invoke-Screen $StateDir "for i in 1 2 3 4 5; do ps -ef | grep '[p]adwire-service' | grep -qv defunct && exit 0; sleep 1; done; exit 1"
    if ($result.ExitCode -ne 0) { throw "the sender is not running on the screen, read $data/sender-*.log there" }
    'the sender is running on the screen'
}

# The startup task runs this as run.ps1 beside the receiver. It restarts the receiver whenever it exits, so a fatal error such as a taken port retries every 5 s.
$runScript = @'
param(
    [Parameter(Mandatory)][string]$Allow,
    [Parameter(Mandatory)][string]$Data,
    [string]$Pad = 'x360',
    [int]$Port = 47400
)
$ErrorActionPreference = 'Continue'

$exe = Join-Path $PSScriptRoot 'padwire-receiver.exe'
$psk = Join-Path $Data 'psk'
$log = Join-Path $Data 'receiver.log'
$max = 1MB

# Keeps the log and one older file of at most $max each.
function Add-LogLine([string]$Line) {
    $file = Get-Item -LiteralPath $log -ErrorAction SilentlyContinue
    if ($null -ne $file -and $file.Length -ge $max) { Move-Item -LiteralPath $log -Destination "$log.1" -Force }
    [IO.File]::AppendAllText($log, "$(Get-Date -Format s) $Line`r`n")
}

while ($true) {
    & $exe --listen "0.0.0.0:$Port" --allow $Allow --pad $Pad --psk-file $psk 2>&1 | ForEach-Object { Add-LogLine "$_" }
    Add-LogLine "run.ps1 receiver exited code=$LASTEXITCODE, restarting in 5 s"
    Start-Sleep -Seconds 5
}
'@

$system = New-Object Security.Principal.SecurityIdentifier 'S-1-5-18'
$admins = New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-544'
$users = New-Object Security.Principal.SecurityIdentifier 'S-1-5-32-545'
$installer = New-Object Security.Principal.SecurityIdentifier 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
# DELETE, FILE_DELETE_CHILD, WRITE_DAC, WRITE_OWNER and GENERIC_ALL.
$unsafe = 0x10000 -bor 0x40 -bor 0x40000 -bor 0x80000 -bor 0x10000000

# PowerShell 7 lacks the overload of CreateDirectory that takes an ACL, which Windows PowerShell 5.1 has.
function Initialize-AclDir([string]$Path, [Security.AccessControl.DirectorySecurity]$Acl) {
    if ($PSVersionTable.PSEdition -eq 'Desktop') { $null = [IO.Directory]::CreateDirectory($Path, $Acl) }
    else { $null = [IO.FileSystemAclExtensions]::Create([IO.DirectoryInfo]::new($Path), $Acl) }
}

# A new folder under the temp folder that SYSTEM and Administrators alone may open, or this user alone outside Windows.
function Initialize-TempDir {
    $path = Join-Path ([IO.Path]::GetTempPath()) ('padwire-' + [guid]::NewGuid())
    if (-not $onWindows) {
        $null = [IO.Directory]::CreateDirectory($path, [IO.UnixFileMode]'UserRead, UserWrite, UserExecute')
        return $path
    }
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @($system, $admins)) {
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule $sid, 'FullControl', 'ContainerInherit, ObjectInherit', 'None', 'Allow'))
    }
    Initialize-AclDir $path $acl
    return $path
}

# The owner of a folder can rewrite its ACL, and a user may create one in ProgramData or C:\ before the install does.
function Assert-Owned([IO.FileSystemInfo]$Item) {
    if (($Item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "$($Item.FullName) is a link, remove it and run the install again"
    }
    $owner = (Get-Acl -LiteralPath $Item.FullName).GetOwner([Security.Principal.SecurityIdentifier])
    if ($owner -ne $system -and $owner -ne $admins) {
        throw "$($Item.FullName) is owned by $owner and not by SYSTEM or Administrators, remove it and run the install again"
    }
    if ($Item -is [IO.DirectoryInfo]) { $Item.GetFileSystemInfos() | ForEach-Object { Assert-Owned $_ } }
}

# Creates the folder with this ACL already in place, or checks the owners of an existing one and sets its ACL.
function Initialize-PrivateDir([string]$Path, [Security.Principal.SecurityIdentifier[]]$Readers) {
    $acl = New-Object Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    $acl.SetOwner($admins)
    $inherit = [Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $propagate = [Security.AccessControl.PropagationFlags]::None
    foreach ($sid in @($system, $admins)) {
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule $sid, 'FullControl', $inherit, $propagate, 'Allow'))
    }
    foreach ($sid in $Readers) {
        $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule $sid, 'ReadAndExecute', $inherit, $propagate, 'Allow'))
    }
    if (Test-Path -LiteralPath $Path) {
        Assert-Owned (Get-Item -LiteralPath $Path -Force)
        Set-Acl -LiteralPath $Path -AclObject $acl
    }
    else { Initialize-AclDir $Path $acl }
}

# Whoever can rename, delete or re-ACL a parent folder can move the installed one away and put their own files at its path.
function Assert-AdminOnlyParent([string]$Path) {
    $trusted = @($system, $admins, $installer)
    $hint = "install under $env:ProgramFiles, the default, or a folder only administrators can change"
    $parent = ([IO.DirectoryInfo]$ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Path)).Parent
    for (; $null -ne $parent; $parent = $parent.Parent) {
        if (-not $parent.Exists) { throw "$($parent.FullName) does not exist and would inherit an ACL users may change, $hint" }
        if (($parent.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "$($parent.FullName) is a link, $hint" }
        $acl = Get-Acl -LiteralPath $parent.FullName
        $owner = $acl.GetOwner([Security.Principal.SecurityIdentifier])
        if ($trusted -notcontains $owner) { throw "$($parent.FullName) is owned by $owner, $hint" }
        foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            $applies = $rule.AccessControlType -eq 'Allow' -and ($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -eq 0
            if ($applies -and ([int64]$rule.FileSystemRights -band $unsafe) -ne 0 -and $trusted -notcontains $rule.IdentityReference) {
                throw "$($parent.FullName) lets $($rule.IdentityReference) rename, delete or re-ACL what it holds, $hint"
            }
        }
    }
}

# Gives gpg copies in a private folder. The files it checks then cannot change before it reads them.
function Assert-Signature([byte[]]$Sums, [string]$Asc) {
    $work = Initialize-TempDir
    try {
        [IO.File]::WriteAllBytes((Join-Path $work 'SHA256SUMS'), $Sums)
        [IO.File]::WriteAllBytes((Join-Path $work 'SHA256SUMS.asc'), [IO.File]::ReadAllBytes($Asc))
        $ErrorActionPreference = 'Continue'
        $status = & gpg --batch --status-fd 1 --verify (Join-Path $work 'SHA256SUMS.asc') (Join-Path $work 'SHA256SUMS') 2>$null
        $verified = $LASTEXITCODE -eq 0
    }
    finally { Remove-Item -LiteralPath $work -Recurse -Force }
    $signers = foreach ($line in $status) {
        $fields = "$line" -split ' '
        if ($fields.Count -ge 3 -and $fields[1] -eq 'VALIDSIG') { $fields[2]; $fields[-1] }
    }
    if (-not $verified -or $signers -notcontains $releaseKey) {
        throw "gpg found no good signature by $releaseKey on SHA256SUMS, import the key from https://h3nc4.com/dreamweaver.asc or download the release again"
    }
}

function ConvertFrom-SumFile([byte[]]$Bytes) {
    $sums = @{}
    foreach ($line in [Text.Encoding]::UTF8.GetString($Bytes) -split "`r?`n") {
        if ($line -match '^([0-9a-fA-F]{64}) [ *](.+)$' -and -not $sums.ContainsKey($Matches[2])) { $sums[$Matches[2]] = $Matches[1].ToLowerInvariant() }
    }
    return $sums
}

# Reads the receiver and the package and refuses them unless the SHA256SUMS at SumsPath lists each with its hash, when that file exists.
# What was hashed is what gets written, so a file swapped after the check is never installed.
function Read-InstallFile([string]$ExePath, [string]$IpkPath, [string]$SumsPath) {
    $files = [pscustomobject]@{ ExePath = $ExePath; Exe = [IO.File]::ReadAllBytes($ExePath); IpkName = ''; Ipk = $null; Log = @() }
    $checked = @(@{ Path = $ExePath; Bytes = $files.Exe })
    if ($IpkPath) {
        $files.IpkName = Split-Path -Leaf $IpkPath
        if ($files.IpkName -notmatch '^[0-9A-Za-z._+-]+\.ipk$') { throw "$IpkPath needs a name of letters, digits and ._+- alone" }
        $files.Ipk = [IO.File]::ReadAllBytes($IpkPath)
        $checked += @{ Path = $IpkPath; Bytes = $files.Ipk }
    }
    $names = ($checked | ForEach-Object { Split-Path -Leaf $_.Path }) -join ', '
    if (-not (Test-Path -LiteralPath $SumsPath)) {
        Write-Warning "no SHA256SUMS beside install.ps1, $names were not checked"
        return $files
    }
    $sumsBytes = [IO.File]::ReadAllBytes($SumsPath)
    if ((Get-Command gpg -ErrorAction SilentlyContinue) -and (Test-Path -LiteralPath "$SumsPath.asc")) {
        Assert-Signature $sumsBytes "$SumsPath.asc"
        $files.Log += 'gpg checked the signature on SHA256SUMS'
    }
    else { Write-Warning 'the signature on SHA256SUMS was not checked, check it as docs/install.md says' }
    $sums = ConvertFrom-SumFile $sumsBytes
    foreach ($file in $checked) {
        $leaf = Split-Path -Leaf $file.Path
        if (-not $sums.ContainsKey($leaf)) { throw "SHA256SUMS has no entry for $leaf" }
        if ((Get-Digest 'SHA256' $file.Bytes) -ne $sums[$leaf]) { throw "$($file.Path) does not match its hash in SHA256SUMS" }
    }
    $files.Log += "$names match SHA256SUMS"
    return $files
}

function Save-ReleaseFile([string]$Url, [string]$Dir, [string[]]$Names) {
    foreach ($n in $Names) {
        try { Invoke-WebRequest -Uri "$Url/$n" -UseBasicParsing -TimeoutSec 120 -OutFile (Join-Path $Dir $n) }
        catch { throw "could not download $Url/$n, $($_.Exception.Message)" }
    }
}

# Returns the receiver and, without -NoIpk, the sender's package, from the release at Url or with -Local from the files given or beside this script.
function Get-InstallFile([string]$Url, [string]$ExePath, [string]$IpkPath, [string]$Beside, [switch]$Local, [switch]$NoIpk) {
    if ($Local) {
        if (-not $ExePath) { $ExePath = Join-Path $Beside 'padwire-receiver.exe' }
        $ExePath = (Resolve-Path -LiteralPath $ExePath).Path
        if (-not $NoIpk) {
            if (-not $IpkPath) {
                $found = @(Get-ChildItem -LiteralPath $Beside -Filter '*.ipk' -File)
                if ($found.Count -ne 1) { throw "found $($found.Count) .ipk files beside install.ps1, pass the sender's with -Ipk" }
                $IpkPath = $found[0].FullName
            }
            $IpkPath = (Resolve-Path -LiteralPath $IpkPath).Path
        }
        return Read-InstallFile -ExePath $ExePath -IpkPath $IpkPath -SumsPath (Join-Path $Beside 'SHA256SUMS')
    }
    # Windows PowerShell 5.1 may offer only TLS 1.0 and 1.1, which GitHub refuses.
    if ($PSVersionTable.PSEdition -eq 'Desktop') { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 }
    $work = Initialize-TempDir
    try {
        Save-ReleaseFile -Url $Url -Dir $work -Names @('SHA256SUMS', 'SHA256SUMS.asc')
        $names = @('padwire-receiver.exe')
        if (-not $NoIpk) {
            $listed = ConvertFrom-SumFile ([IO.File]::ReadAllBytes((Join-Path $work 'SHA256SUMS')))
            $ipks = @($listed.Keys | Where-Object { $_ -match '^[0-9A-Za-z._+-]+\.ipk$' })
            if ($ipks.Count -ne 1) { throw "SHA256SUMS at $Url lists $($ipks.Count) .ipk files, expected one" }
            $names += $ipks[0]
        }
        Save-ReleaseFile -Url $Url -Dir $work -Names $names
        $ipkFile = if ($NoIpk) { '' } else { Join-Path $work $names[1] }
        $files = Read-InstallFile -ExePath (Join-Path $work $names[0]) -IpkPath $ipkFile -SumsPath (Join-Path $work 'SHA256SUMS')
        $files.Log = @("downloaded $($names -join ', ') from $Url") + $files.Log
        return $files
    }
    finally { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
}

# Marks the folder when it also makes its parent, so -Uninstall leaves a parent the user had.
function New-TvDir([string]$Path) {
    $parent = Split-Path -Parent $Path
    $madeParent = $parent -and -not (Test-Path -LiteralPath $parent)
    $null = New-Item -ItemType Directory -Force -Path $Path
    if ($madeParent) { $null = New-Item -ItemType File -Force -Path (Join-Path $Path 'made-parent') }
}

function Remove-TvDir([string]$Path) {
    $parent = Split-Path -Parent $Path
    $madeParent = Test-Path -LiteralPath (Join-Path $Path 'made-parent')
    Remove-Item -LiteralPath $Path -Recurse -Force
    if ($madeParent -and -not (Get-ChildItem -LiteralPath $parent -Force | Select-Object -First 1)) {
        Remove-Item -LiteralPath $parent -Force
    }
}

# Removes what an install under this name added, the sender on the screen first unless -ReceiverOnly is given.
function Uninstall-Padwire([string]$Name, [string]$InstallDir, [string]$DataDir, [string]$TvDir, [switch]$ReceiverOnly, [switch]$KeepPsk) {
    $exePath = Join-Path $InstallDir 'padwire-receiver.exe'
    $pskPath = Join-Path $DataDir 'psk'
    if (-not $ReceiverOnly -and (Test-Path -LiteralPath (Join-Path $TvDir 'ssh_config'))) {
        $result = Invoke-Screen -StateDir $TvDir -Command "tr -d '\r' | sh -s" -Text $remoteRemove
        if ($result.ExitCode -ne 0) {
            throw "could not remove the sender from the screen, switch it on with Developer Mode active and run this again, or pass -ReceiverOnly: $($result.Out)"
        }
        'removed the sender from the screen'
        Remove-TvDir $TvDir
    }

    if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) {
        Stop-ScheduledTask -TaskName $Name
        Unregister-ScheduledTask -TaskName $Name -Confirm:$false
    }
    # Only the receiver at $exePath, so a receiver installed under another name keeps running.
    Get-CimInstance Win32_Process -Filter "Name = 'padwire-receiver.exe'" |
        Where-Object { $_.ExecutablePath -eq $exePath } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
    Remove-NetFirewallRule -DisplayName $Name -ErrorAction SilentlyContinue

    # Windows holds the lock on an exe for a moment after its process is killed, so this retries.
    for ($i = 0; $i -lt 20 -and (Test-Path -LiteralPath $InstallDir); $i++) {
        Remove-Item -LiteralPath $InstallDir -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path -LiteralPath $InstallDir) { Start-Sleep -Milliseconds 250 }
    }
    if (Test-Path -LiteralPath $DataDir) {
        if ($KeepPsk) {
            Get-ChildItem -LiteralPath $DataDir -Force | Where-Object { $_.FullName -ne $pskPath } | Remove-Item -Recurse -Force
        }
        else { Remove-Item -LiteralPath $DataDir -Recurse -Force }
    }

    $left = @()
    if (Test-Path -LiteralPath $InstallDir) { $left += $InstallDir }
    if (-not $KeepPsk -and (Test-Path -LiteralPath $DataDir)) { $left += $DataDir }
    if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) { $left += "task $Name" }
    if (Get-NetFirewallRule -DisplayName $Name -ErrorAction SilentlyContinue) { $left += "firewall rule $Name" }
    if ($left.Count -gt 0) { throw "left behind: $($left -join ', ')" }
    if ($KeepPsk -and (Test-Path -LiteralPath $pskPath)) { "removed $Name, kept $pskPath" } else { "removed $Name" }
}

$admin = [Security.Principal.WindowsBuiltInRole]::Administrator
if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole($admin)) {
    throw 'run install.ps1 from an elevated PowerShell'
}
if ($Uninstall) {
    Uninstall-Padwire -Name $Name -InstallDir $InstallDir -DataDir $DataDir -TvDir $TvDir -ReceiverOnly:$ReceiverOnly -KeepPsk:$KeepPsk
    return
}
$ip = $null
if (-not [Net.IPAddress]::TryParse($Screen, [ref]$ip)) { throw "-Screen $Screen is not an IP address" }
$Screen = $ip.ToString()
if (-not $ReceiverOnly) {
    foreach ($tool in @('ssh', 'scp', 'ssh-keygen')) {
        if (-not (Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue)) {
            throw "$tool is missing, add the OpenSSH client in Settings, Optional features, or pass -ReceiverOnly"
        }
    }
}

# Windows PowerShell 5.1 leaves $PSScriptRoot empty in a param default under -File, so the files beside the script are looked up here.
$local = $Offline -or $Exe -or $Ipk -or (-not $ReleaseUrl -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'padwire-receiver.exe')))
if ($ReleaseUrl) { $ReleaseUrl = $ReleaseUrl.TrimEnd('/') }
elseif (-not $local) {
    if ($releaseVersion -notmatch '^[0-9]+\.[0-9]+\.[0-9]+') {
        throw 'this install.ps1 names no release, use the one from a release, or pass -Offline with the files beside it'
    }
    $ReleaseUrl = "https://github.com/h3nc4/padwire/releases/download/v$releaseVersion"
}
$files = Get-InstallFile -Url $ReleaseUrl -ExePath $Exe -IpkPath $Ipk -Beside $PSScriptRoot -Local:$local -NoIpk:$ReceiverOnly
$files.Log

$dest = Join-Path $InstallDir 'padwire-receiver.exe'
$run = Join-Path $InstallDir 'run.ps1'
$psk = Join-Path $DataDir 'psk'
$powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$taskArgs = "-NoProfile -ExecutionPolicy Bypass -File `"$run`" -Allow $Screen -Pad $Pad -Port $Port -Data `"$DataDir`""

# Checked before anything stops. A refused install then leaves the current receiver running.
foreach ($dir in @($InstallDir, $DataDir)) {
    Assert-AdminOnlyParent $dir
    if (Test-Path -LiteralPath $dir) { Assert-Owned (Get-Item -LiteralPath $dir -Force) }
}

$receiver = $null
if (-not $ReceiverOnly) {
    if (-not $PcAddress) {
        $PcAddress = Find-NetRoute -RemoteIPAddress $Screen -ErrorAction SilentlyContinue |
            Where-Object { $_.PSObject.Properties['IPAddress'] -and $_.IPAddress } |
            Select-Object -First 1 -ExpandProperty IPAddress
        if (-not $PcAddress) { throw "no route from this PC to $Screen, pass this PC's address with -PcAddress" }
    }
    if (-not [Net.IPAddress]::TryParse($PcAddress, [ref]$ip)) { throw "-PcAddress $PcAddress is not an IP address" }
    $receiver = if ($ip.AddressFamily -eq 'InterNetworkV6') { "[$ip]:$Port" } else { "${ip}:$Port" }
}

# The receiver needs the ViGEmBus driver. Setups 1.21.442 and older register an updater that contacts the project's old domain.
# Setup 1.22.0 removes it and keeps driver 1.21.442. Only the updater task tells the two apart.
$findBus = { Get-CimInstance Win32_PnPSignedDriver | Where-Object { $_.HardwareID -eq 'Nefarius\ViGEmBus\Gen1' } | Select-Object -First 1 }
if ($null -eq (& $findBus)) {
    if (-not (Get-Command winget -ErrorAction SilentlyContinue)) { throw 'ViGEmBus is not installed, install it with: winget install ViGEm.ViGEmBus' }
    'installing ViGEmBus with winget'
    & winget install --id ViGEm.ViGEmBus --exact --silent --accept-package-agreements --accept-source-agreements
    if ($null -eq (& $findBus)) { throw 'ViGEmBus is still missing after winget, install it with: winget install ViGEm.ViGEmBus' }
}
if (Get-ScheduledTask -TaskName 'ViGEmBus_Updater' -ErrorAction SilentlyContinue) {
    Write-Warning 'the ViGEmBus_Updater task of a ViGEmBus setup older than 1.22 is registered, upgrade it with: winget upgrade ViGEm.ViGEmBus'
}

function Read-Key {
    if ([Console]::IsInputRedirected) { $text = [Console]::In.ReadLine() }
    else {
        $prompt = 'pre-shared key, 64 hex characters'
        if (Test-Path -LiteralPath $psk) { $prompt += ', or Enter to keep the current one' }
        $secure = Read-Host -Prompt $prompt -AsSecureString
        $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($secure)
        try { $text = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr) }
        finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }
    }
    if ($null -eq $text) { $text = '' }
    return $text.Trim()
}

# Both ends take the key from here, so a run that installs both keeps the installed one or makes a new one.
if ($ReceiverOnly) { $key = Read-Key }
elseif (-not $NewKey -and (Test-Path -LiteralPath $psk)) { $key = ([IO.File]::ReadAllText($psk)).Trim() }
else {
    $random = New-Object byte[] 32
    $rng = [Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($random) } finally { $rng.Dispose() }
    $key = [BitConverter]::ToString($random).Replace('-', '').ToLowerInvariant()
}
if ($key -eq '') {
    if (-not (Test-Path -LiteralPath $psk)) { throw 'no key given and none installed' }
}
elseif ($key -notmatch '^[0-9a-fA-F]{64}$') { throw 'the key must be 64 hex characters' }

if (Get-ScheduledTask -TaskName $Name -ErrorAction SilentlyContinue) { Stop-ScheduledTask -TaskName $Name }
# Only the receiver at $dest, so a receiver installed under another name keeps running.
Get-CimInstance Win32_Process -Filter "Name = 'padwire-receiver.exe'" |
    Where-Object { $_.ExecutablePath -eq $dest } |
    ForEach-Object { Stop-Process -Id $_.ProcessId -Force }

Initialize-PrivateDir $InstallDir @($users)
if ($files.ExePath -ne $dest) {
    # Windows holds the lock on an exe for a moment after its process is killed, so this retries.
    for ($i = 0; ; $i++) {
        try { [IO.File]::WriteAllBytes($dest, $files.Exe); break }
        catch { if ($i -ge 20) { throw } else { Start-Sleep -Milliseconds 250 } }
    }
}
[IO.File]::WriteAllText($run, $runScript)

# SYSTEM and Administrators alone, so the key inherits that ACL from its first byte.
Initialize-PrivateDir $DataDir @()
if (Test-Path -LiteralPath $psk) {
    icacls $psk /reset | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls $psk failed" }
}
if ($key -ne '') { [IO.File]::WriteAllText($psk, "$key`r`n", (New-Object Text.UTF8Encoding $false)) }

# Private alone by default. The rule then admits nothing on a network that Windows files as Public.
$profiles = if ($DomainProfile) { @('Private', 'Domain') } else { @('Private') }
Remove-NetFirewallRule -DisplayName $Name -ErrorAction SilentlyContinue
New-NetFirewallRule -DisplayName $Name -Direction Inbound -Program $dest -Protocol UDP -LocalPort $Port `
    -RemoteAddress $Screen -Profile $profiles -Action Allow | Out-Null

Unregister-ScheduledTask -TaskName $Name -Confirm:$false -ErrorAction SilentlyContinue
Register-ScheduledTask -TaskName $Name -Action (New-ScheduledTaskAction -Execute $powershell -Argument $taskArgs) `
    -Trigger (New-ScheduledTaskTrigger -AtStartup) `
    -Principal (New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest) `
    -Settings (New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0 -RestartCount 3 `
        -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries) | Out-Null
Start-ScheduledTask -TaskName $Name

"installed $Name at $InstallDir, UDP $Port from $Screen on the $($profiles -join ' and ') profile, pad $Pad, log in $(Join-Path $DataDir 'receiver.log')"
if ($ReceiverOnly) { return }

# The screen's key and host key stay in this user's profile, so a later run or -Uninstall needs no Key Server.
$state = $TvDir
New-TvDir $state
$stagedIpk = Join-Path $state $files.IpkName
[IO.File]::WriteAllBytes($stagedIpk, $files.Ipk)
try {
    Install-Screen -Screen $Screen -StateDir $state -Ipk $stagedIpk -Psk $key -Receiver $receiver -HostKey $ScreenHostKey -Passphrase $Passphrase
}
finally { Remove-Item -LiteralPath $stagedIpk -Force -ErrorAction SilentlyContinue }
'done, now switch Key Server off in the Developer Mode app, since it serves the screen''s SSH key to anyone on the LAN'
