# Runs the screen half of install.ps1 and its -Uninstall against the rig, with the screen at SCREEN and its host key in HOSTKEY.
# /w/install.ps1 is the copy the release step stamped with VERSION, and RELEASE is the URL of that release on the rig.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$tv = $env:SCREEN
$script:fail = 0
function Test-Equal($got, $want, $name) {
    if ("$got" -ceq "$want") { "ok   $name" } else { "FAIL ${name}: got '$got', want '$want'"; $script:fail = 1 }
}
function ConvertTo-Secret([string]$Text) {
    $secret = New-Object Security.SecureString
    foreach ($c in $Text.ToCharArray()) { $secret.AppendChar($c) }
    $secret.MakeReadOnly()
    return $secret
}
function Get-Failure($block) { try { & $block | Out-Null; 'no error' } catch { $_.Exception.Message } }

# Defines the functions and the named here-strings of a script without running its body.
function Import-Part([string]$Path, [string[]]$Vars, [switch]$NoFunctions) {
    $ast = [Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$null)
    if (-not $NoFunctions) {
        foreach ($f in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] }, $false)) {
            . ([scriptblock]::Create($f.Extent.Text.Replace('function ', 'function script:')))
        }
    }
    foreach ($a in $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.AssignmentStatementAst] }) {
        if ($Vars -contains $a.Left.VariablePath.UserPath) {
            Set-Variable -Scope Script -Name $a.Left.VariablePath.UserPath -Value ([scriptblock]::Create($a.Right.Extent.Text).Invoke()[0])
        }
    }
}
Import-Part /w/install.ps1 @('remoteLuna', 'remoteStop', 'remoteInstall', 'remoteRemove', 'runScript', 'releaseVersion', 'releaseKey', 'onWindows')

$psk = 'ab' * 32
$sec = ConvertTo-Secret $env:PASS
$ipk = '/tmp/ipk/com.h3nc4.padwire_0.1.0_arm.ipk'
New-Item -ItemType Directory -Force /tmp/ipk | Out-Null
[IO.File]::WriteAllText($ipk, "!<arch>`ndebian-binary   1733000000  0     0     100644  4         ``n2.0`n")
$bad = '/tmp/ipk/bad.ipk'
[IO.File]::WriteAllText($bad, "!<arch>`ndebian-binary/  0           0     0     644     4         ``n2.0`n")
function Invoke-Rig([string]$cmd) { & ssh -F "$d/ssh_config" -n tv $cmd }

$d = '/tmp/state one/tv'
New-TvDir $d
$m = Get-Failure { Install-Screen -Screen $tv -StateDir $d -Ipk $ipk -Psk $psk -Receiver '192.0.2.10:47400' -HostKey 'SHA256:nope' -Passphrase $sec }
Test-Equal ($m -like '-ScreenHostKey SHA256:nope is not among them') True -Name "wrong host key pin refused: $m"
Test-Equal (Test-Path "$d/known_hosts") False -Name 'refused host key leaves no known_hosts'
Test-Equal (Test-Path "$d/key") False -Name 'refused host key fetches no key'

$t = [Diagnostics.Stopwatch]::StartNew()
$out = Install-Screen -Screen $tv -StateDir $d -Ipk $ipk -Psk $psk -Receiver '192.0.2.10:47400' -HostKey $env:HOSTKEY -Passphrase $sec
$t.Stop()
$out | ForEach-Object { "info $_" }
"info first install took $([int]$t.Elapsed.TotalSeconds) s"
Test-Equal ($t.Elapsed.TotalSeconds -lt 30) True -Name 'install ends on the final state, not on the fake 30 s hold'
Test-Equal (@(Get-Content "$d/known_hosts").Count) 1 -Name 'one host key recorded'
Test-Equal (& stat -c %a "$d/key") 600 -Name 'key mode 600'
Test-Equal (Get-Content "$d/key" -TotalCount 1) '-----BEGIN OPENSSH PRIVATE KEY-----' -Name 'key rewritten unencrypted'
Test-Equal (@(Get-ChildItem $d -Filter '*part*').Count + @(Get-ChildItem $d -Filter '*askpass*').Count + @(Get-ChildItem $d -Filter '*.new').Count) 0 -Name 'no part, askpass or scan file left'
$app = '/media/developer/apps/usr/palm/applications/com.h3nc4.padwire'
$data = '/media/developer/apps/var/lib/com.h3nc4.padwire'
Test-Equal ((Invoke-Rig "stat -c '%U %a' $app")) 'root 755' -Name "the installer leaves the app folder root-owned and 0755, as the screen's does"
Test-Equal ((Invoke-Rig "stat -c '%U %G %a' $data")) 'prisoner devmode 770' -Name "the install makes the key's folder for the shell's group"
Test-Equal ((Invoke-Rig "cat $data/psk") -join '|') $psk -Name 'psk on the screen'
Test-Equal ((Invoke-Rig "stat -c %a $data/psk")) 640 -Name 'psk mode 640'
Test-Equal ((Invoke-Rig "cat $data/receiver")) '192.0.2.10:47400' -Name 'receiver address on the screen'
Test-Equal ((Invoke-Rig "cat $data/sender-seen") -join '|') "$psk|192.0.2.10:47400" -Name 'sender started after both files were written'
Test-Equal ((Invoke-Rig 'ls -A /media/developer/temp | wc -l')) 0 -Name 'upload removed'
Test-Equal ((Invoke-Rig 'cat /var/log/luna/activity')) 'registered' -Name 'boot activity registered'
Test-Equal ((Invoke-Rig "ps -ef | grep '[p]adwire-service' | grep -vc defunct")) 1 -Name 'one sender running'
Test-Equal ((Invoke-Rig 'grep -c closed-stdin /var/log/luna/calls')) 0 -Name 'no call ran with stdin closed'

$t = [Diagnostics.Stopwatch]::StartNew()
$out = Install-Screen -Screen $tv -StateDir $d -Ipk $ipk -Psk $psk -Receiver '192.0.2.11:47401' -Passphrase $null
$t.Stop()
"info second install took $([int]$t.Elapsed.TotalSeconds) s"
Test-Equal ($out -match 'logged in to the screen with the key').Count 1 -Name 'rerun reuses the stored key without a prompt'
Test-Equal ($out -match 'using the host key').Count 1 -Name 'rerun reuses the recorded host key'
Test-Equal ((Invoke-Rig "cat $data/sender-stops 2>/dev/null | wc -l")) 1 -Name 'rerun stopped the old sender'
$runs = @(Invoke-Rig "cat $data/sender-runs")
$first = ($runs[0] -split ' ')[1]
$second = ($runs[-1] -split ' ')[1]
Test-Equal (($runs -join '|') -match "^started $first \S+\|stopped $first \S+\|started $second \S+$") True -Name "the first sender exited before the second started: $($runs -join ', ')"
Test-Equal ($first -ne $second) True -Name 'rerun replaced the sender process'
Test-Equal ((Invoke-Rig "ps -ef | grep '[p]adwire-service' | grep -vc defunct")) 1 -Name 'one sender running after the rerun'
Test-Equal ((Invoke-Rig "cat $data/receiver")) '192.0.2.11:47401' -Name 'rerun rewrote the receiver address'
Test-Equal ((Invoke-Rig 'wc -l </var/log/luna/installs')) 2 -Name 'two installs'

$m = Get-Failure { Install-Screen -Screen $tv -StateDir $d -Ipk $bad -Psk $psk -Receiver '192.0.2.10:47400' -Passphrase $null }
Test-Equal ($m -like '*IPK Extraction Failure*') True -Name "a package the installer refuses fails: $m"
Test-Equal ((Invoke-Rig 'ls -A /media/developer/temp | wc -l')) 0 -Name 'refused upload removed'

$d2 = '/tmp/state two'
New-Item -ItemType Directory -Force $d2 | Out-Null
$m = Get-Failure { Install-Screen -Screen $tv -StateDir $d2 -Ipk $ipk -Psk $psk -Receiver '192.0.2.10:47400' -HostKey $env:HOSTKEY -Passphrase (ConvertTo-Secret 'AAAAAA') }
Test-Equal ($m -like 'wrong passphrase*') True -Name "wrong passphrase fails: $m"
Test-Equal (@(Get-ChildItem $d2 -Filter 'key*').Count) 0 -Name 'wrong passphrase leaves no key'
$m = Get-Failure { Get-ScreenKey -TvHost $tv -KeyPath "$d2/key" -Passphrase (ConvertTo-Secret 'abc') }
Test-Equal ($m -like 'the passphrase is the 6 letters*') True -Name "malformed passphrase fails: $m"
$m = Get-Failure { Get-ScreenKey -TvHost $env:ABSENT -KeyPath "$d2/key" -Passphrase $sec }
Test-Equal ($m -like 'no key at*is Key Server on?*') True -Name "Key Server off fails: $m"
Test-Equal (@(Get-ChildItem $d2 -Filter 'key*').Count) 0 -Name 'failed fetches leave no key, part or askpass'

$rel = $env:RELEASE
Test-Equal $releaseVersion $env:VERSION -Name 'the release step stamped its version'
Test-Equal ((Get-Content -Raw /w/install-tree.ps1) -match "releaseVersion = '@VERSION@'") True -Name 'the copy in the tree names no release'
Test-Equal ((Get-Content -Raw /w/install.ps1) -match [regex]::Escape("releases/download/v`$releaseVersion")) True -Name 'the default URL is the release of that version'
function Get-Result($block) {
    $out = @(& $block 3>&1)
    [pscustomobject]@{ Files = ($out | Where-Object { $_ -isnot [Management.Automation.WarningRecord] }); Warnings = ($out | Where-Object { $_ -is [Management.Automation.WarningRecord] }) -join '|' }
}
$sums = ConvertFrom-SumFile (Invoke-WebRequest -UseBasicParsing "$rel/SHA256SUMS").RawContentStream.ToArray()
$ipkName = "com.h3nc4.padwire_$($env:VERSION)_arm.ipk"
$r = Get-Result { Get-InstallFile -Url $rel }
Test-Equal $r.Files.IpkName $ipkName -Name 'the release lists one .ipk'
Test-Equal (Get-Digest 'SHA256' $r.Files.Exe) $sums['padwire-receiver.exe'] -Name 'the downloaded receiver is the release one'
Test-Equal (Get-Digest 'SHA256' $r.Files.Ipk) $sums[$ipkName] -Name 'the downloaded .ipk is the release one'
Test-Equal (($r.Files.Log -join '|') -like "downloaded padwire-receiver.exe, $ipkName from $rel|padwire-receiver.exe, $ipkName match SHA256SUMS") True -Name "download is logged: $($r.Files.Log -join ', ')"
Test-Equal ($r.Warnings -like '*signature on SHA256SUMS was not checked*') True -Name 'no gpg warns that the signature was not checked'
Test-Equal (@(Get-ChildItem ([IO.Path]::GetTempPath()) -Filter 'padwire-*').Count) 0 -Name 'the download folder is removed'
$r = Get-Result { Get-InstallFile -Url $rel -NoIpk }
Test-Equal "$($r.Files.IpkName)|$($null -eq $r.Files.Ipk)" '|True' -Name '-ReceiverOnly downloads no .ipk'
$m = Get-Failure { Get-InstallFile -Url ($rel -replace '/[^/]+$', '/bad') 3>$null }
Test-Equal ($m -like "*$ipkName does not match its hash in SHA256SUMS") True -Name "a release .ipk that does not match is refused: $m"
$m = Get-Failure { Get-InstallFile -Url ($rel -replace '/[^/]+$', '/v0.0.0') 3>$null }
Test-Equal ($m -like 'could not download */v0.0.0/SHA256SUMS*') True -Name "a missing release is refused: $m"
$shim = '/tmp/gpgshim'
New-Item -ItemType Directory -Force $shim | Out-Null
$savedPath = $env:PATH
$env:PATH = "${shim}:$env:PATH"
[IO.File]::WriteAllText("$shim/gpg", "#!/bin/sh`necho '[GNUPG:] VALIDSIG 0123 2026-01-01 0 4 0 1 10 00 $releaseKey'`n")
& chmod 755 "$shim/gpg"
$r = Get-Result { Get-InstallFile -Url $rel }
Test-Equal ($r.Files.Log -contains 'gpg checked the signature on SHA256SUMS') True -Name 'a good signature by the release key is reported'
[IO.File]::WriteAllText("$shim/gpg", "#!/bin/sh`necho '[GNUPG:] VALIDSIG 0123 2026-01-01 0 4 0 1 10 00 $releaseKey'`nexit 1`n")
$m = Get-Failure { Get-InstallFile -Url $rel }
Test-Equal ($m -like "gpg found no good signature by $releaseKey*") True -Name "a failed gpg run is refused whatever it printed: $m"
$env:PATH = $savedPath

$beside = '/tmp/beside'
New-Item -ItemType Directory -Force $beside | Out-Null
[IO.File]::WriteAllText("$beside/padwire-receiver.exe", 'MZ local')
Copy-Item $ipk $beside
$r = Get-Result { Get-InstallFile -Local -Beside $beside }
Test-Equal "$($r.Files.IpkName)|$([Text.Encoding]::ASCII.GetString($r.Files.Exe))" "$(Split-Path -Leaf $ipk)|MZ local" -Name 'offline takes the files beside the script'
Test-Equal ($r.Warnings -like 'no SHA256SUMS beside install.ps1*') True -Name 'offline without SHA256SUMS warns'
[IO.File]::WriteAllText("$beside/SHA256SUMS", "$('0' * 64)  padwire-receiver.exe`n")
$m = Get-Failure { Get-InstallFile -Local -Beside $beside 3>$null }
Test-Equal ($m -like '*padwire-receiver.exe does not match its hash in SHA256SUMS') True -Name "offline checks the SHA256SUMS beside it: $m"
Copy-Item $bad $beside
$m = Get-Failure { Get-InstallFile -Local -Beside $beside 3>$null }
Test-Equal ($m -like 'found 2 .ipk files beside install.ps1*') True -Name "two packages beside the script are refused: $m"

$errs = $null
$runAst = [Management.Automation.Language.Parser]::ParseInput($runScript, [ref]$null, [ref]$errs)
Test-Equal $errs.Count 0 -Name 'the embedded run.ps1 parses'
Test-Equal (($runAst.ParamBlock.Parameters | ForEach-Object { $_.Name.VariablePath.UserPath }) -join ',') 'Allow,Data,Pad,Port' -Name 'run.ps1 takes the task arguments'
$cmd = Get-Command /w/install.ps1
Test-Equal (($cmd.ParameterSets | ForEach-Object Name | Sort-Object) -join ',') 'Install,Uninstall' -Name 'two parameter sets'
$un = $cmd.ParameterSets | Where-Object Name -eq 'Uninstall'
Test-Equal (($un.Parameters | Where-Object IsMandatory | ForEach-Object Name) -join ',') 'Uninstall' -Name '-Uninstall needs no other parameter'
Test-Equal (@(@('KeepPsk', 'ReceiverOnly', 'Name', 'TvDir') | Where-Object { $un.Parameters.Name -notcontains $_ }).Count) 0 -Name '-Uninstall takes -KeepPsk, -ReceiverOnly, -Name and -TvDir'
Test-Equal ($un.Parameters.Name -contains 'Screen') False -Name '-Uninstall takes no -Screen'

$config = "$d/ssh_config"
$r = Invoke-Tool 'ssh' @('-F', $config, 'tv', "tr -d '\r' | sh -s") ([Text.Encoding]::UTF8.GetBytes($remoteRemove))
Test-Equal $r.ExitCode 0 -Name "remove script exits 0: $($r.Out)"
Test-Equal ((Invoke-Rig "test -d $app && echo present || echo gone")) 'gone' -Name 'package removed'
Test-Equal ((Invoke-Rig "test -e $data && echo present || echo gone")) 'gone' -Name 'key, address and logs removed'
Test-Equal ((Invoke-Rig 'test -f /var/log/luna/activity && echo present || echo gone')) 'gone' -Name 'boot activity cancelled'
Test-Equal ((Invoke-Rig "ps -ef | grep '[p]adwire-service' | grep -vc defunct")) 0 -Name 'sender stopped before the package went'
$r = Invoke-Tool 'ssh' @('-F', $config, 'tv', "tr -d '\r' | sh -s") ([Text.Encoding]::UTF8.GetBytes($remoteRemove))
Test-Equal $r.ExitCode 0 -Name 'remove again exits 0'

# -Uninstall itself, with stand-ins for the Windows cmdlets it calls after the screen.
$out = Install-Screen -Screen $tv -StateDir $d -Ipk $ipk -Psk $psk -Receiver '192.0.2.10:47400' -Passphrase $null
function script:Get-ScheduledTask { }
function script:Get-NetFirewallRule { }
function script:Remove-NetFirewallRule { }
function script:Get-CimInstance { }
$unArgs = @{ Name = 'padwire test'; InstallDir = '/tmp/un/install'; DataDir = '/tmp/un/data'; TvDir = $d }
$InstallDir = $unArgs.InstallDir
$DataDir = $unArgs.DataDir
New-Item -ItemType Directory -Force $InstallDir, $DataDir | Out-Null
foreach ($f in @("$InstallDir/padwire-receiver.exe", "$InstallDir/run.ps1", "$DataDir/psk", "$DataDir/receiver.log")) { [IO.File]::WriteAllText($f, 'x') }
$keep = '/tmp/keep'
Copy-Item -Recurse $d $keep
& chmod 600 "$keep/key"
[IO.File]::WriteAllText("$keep/ssh_config", [IO.File]::ReadAllText("$d/ssh_config").Replace($d, $keep))
$out = @(Uninstall-Padwire @unArgs -KeepPsk)
$out | ForEach-Object { "info $_" }
Test-Equal ($out -contains 'removed the sender from the screen') True -Name '-Uninstall removes the sender from the screen'
Test-Equal (& ssh -F "$keep/ssh_config" -n tv "test -d $app && echo present || echo gone") 'gone' -Name '-Uninstall removed the package'
Test-Equal (& ssh -F "$keep/ssh_config" -n tv "test -e $data && echo present || echo gone") 'gone' -Name '-Uninstall removed the key, address and logs'
Test-Equal (Test-Path $d) False -Name '-Uninstall removes the screen key and host key here'
Test-Equal (Test-Path $InstallDir) False -Name '-Uninstall removes the install folder'
Test-Equal (Test-Path (Split-Path -Parent $d)) False -Name '-Uninstall removes the empty folder the install made around the screen key'
Test-Equal ((Get-ChildItem $DataDir -Name) -join ',') 'psk' -Name '-KeepPsk keeps the key alone'
Test-Equal $out[-1] "removed padwire test, kept $DataDir/psk" -Name '-KeepPsk says it kept the key'
Test-Equal (@(Uninstall-Padwire @unArgs -ReceiverOnly)[-1]) 'removed padwire test' -Name '-Uninstall -ReceiverOnly without a screen login'
Test-Equal (Test-Path $DataDir) False -Name '-Uninstall without -KeepPsk removes the key'
$own = '/tmp/own'
New-TvDir "$own/tv"
[IO.File]::WriteAllText("$own/other", 'x')
Remove-TvDir "$own/tv"
Test-Equal ((Get-ChildItem $own -Name) -join ',') 'other' -Name '-Uninstall keeps the folder it made once that holds something else'
New-TvDir "$own/tv"
Remove-Item "$own/other"
Remove-TvDir "$own/tv"
Test-Equal (Test-Path $own) True -Name '-Uninstall keeps an empty folder the install did not make'
exit $script:fail
