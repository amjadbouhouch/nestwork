# `nestwork exec` to Windows peers

On a Windows machine, Rayfish's mesh SSH server runs every command with **Windows PowerShell 5.1**
(`powershell.exe -NoProfile -NonInteractive`), not a Unix shell. `nestwork exec` finds this out and
quotes the command for PowerShell, so the arguments you type still arrive unchanged.

```sh
nestwork exec win1 -- hostname                       # the machine name
nestwork exec win1 -- Get-ChildItem 'C:\Users'       # cmdlets and aliases work too
nestwork exec win1 -- cmd /c exit 7; echo $?         # 7: the program's exit code
```

## How nestwork knows the peer runs Windows

Before the command, `exec` asks the peer's SFTP server for its home folder (one SFTP request per
`exec`). Windows answers in the `/C:/Users/<name>` form; any other answer means a Unix shell.

If SFTP does not answer (on Windows, Rayfish needs `C:\Windows\System32\OpenSSH\sftp-server.exe`,
see [windows-peer-setup.md](windows-peer-setup.md)), `exec` prints

```
nestwork: could not tell whether "win1" runs Windows (no SFTP answer); quoting the command for a Unix shell
```

and quotes for Unix, as before. On a Windows peer the command then does not run as typed: install
the SFTP helper there.

## What differs from Unix peers

| | Unix peer | Windows peer |
|---|---|---|
| Runs the command with | the login shell (`sh`, `bash`, `zsh`, `fish`, `csh`/`tcsh`) | Windows PowerShell 5.1 |
| First word | a program or shell builtin | a program, `.ps1` script, cmdlet, function or alias (run with `&`) |
| Arguments | literal; nothing is expanded | literal; nothing is expanded (`$`, `` ` ``, `;`, `\|`, `&`, `(`, `{`, `@`, `#`, a leading `-` are plain text) |
| Empty argument `''` | passed | **refused** (exit 255): PowerShell 5.1 drops it |
| Argument with `"` | passed | **refused** (exit 255): PowerShell 5.1 does not escape it for the program |
| Argument with a space ending in `\` | passed | **refused** (exit 255): the `\` would escape PowerShell's closing quote |
| Newline in an argument | refused (exit 2) | refused (exit 2): the check runs before nestwork knows the peer's OS |
| Exit status | the command's | the program's exit code; for a cmdlet 0, or 1 if it failed |
| Longest command | no limit of nestwork's | about 10 000 characters after quoting |

Why the refusals: Windows programs get one command line, not a list of arguments, and Windows
PowerShell 5.1 builds that line without escaping. A refused argument would reach the program
changed, so nestwork stops instead (the message names the word and a workaround).

## Pipelines, quotes and PowerShell code

`exec` runs one command with literal arguments. For a pipeline, start PowerShell yourself:

```sh
nestwork exec win1 -- powershell -NoProfile -Command 'Get-Process | Select-Object -First 3'
```

For code that needs `"` or an empty string, send it encoded (base64 of the UTF-16LE text; no
quoting problems at all):

```sh
code='Write-Output "a ""quoted"" word"; Write-Output ""'
nestwork exec win1 -- powershell -NoProfile -EncodedCommand "$(printf %s "$code" | iconv -t UTF-16LE | base64 | tr -d '\n')"
```

Or put the code in a `.ps1` script on the Windows machine and run that, or use
`nestwork shell win1` for an interactive PowerShell.

## Things PowerShell does that a Unix shell does not

- **Batch files** (`.cmd`, `.bat`, including tools installed as one, like `npm`) are run by
  `cmd.exe`, which reads `&`, `|`, `<`, `>`, `^` and `%VAR%` in the arguments again. Do not pass
  text you did not write to a batch file.
- **A program parses its own command line.** Most use the Microsoft C rules, which give back the
  arguments exactly; a few (`cmd /c`, `echo`-like tools) see the raw line.
- **Output goes through PowerShell** on its way to you; binary output from a Windows program may
  not arrive byte for byte.
