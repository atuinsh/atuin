# Known Issues

- SQLite has some issues with ZFS in certain configurations. As Atuin uses SQLite, this may cause your shell to become slow! We've got an [issue](https://github.com/atuinsh/atuin/issues/952) to track, with some workarounds
- SQLite also doesn't tend to like network filesystems (for example, NFS)

## PowerShell with Microsoft Coreutils

If you also use [Microsoft Coreutils](https://github.com/microsoft/coreutils) in PowerShell, Atuin may stop recording new commands. <kbd>Ctrl</kbd>+<kbd>R</kbd> search still works, because it is a separate key binding.

Atuin and the profile block that Coreutils adds both define a function called `PSConsoleHostReadLine`. Whichever your profile loads last wins.

To check which one is active, run:

```powershell
(Get-Command PSConsoleHostReadLine).ModuleName
```

If this prints `Atuin`, Atuin's function is active and your problem has a different cause. If it prints nothing, something has replaced it.

As a workaround, load Atuin **after** the Coreutils block. In other words, put your `atuin init powershell | Out-String | Invoke-Expression` line below that block, and keep any flags you already pass to `atuin init`. PowerShell loads `Profile.ps1` before `Microsoft.PowerShell_profile.ps1`. So if the Coreutils block is in `Microsoft.PowerShell_profile.ps1`, the Atuin line needs to go at the end of that file, not in `Profile.ps1`.

This workaround has a cost. With a current version of PSReadLine, Atuin does not call the function that it replaces. This means Coreutils no longer rewrites commands that you type at the interactive prompt, so commands such as `ls` may no longer run the Coreutils version. At the moment, only one of the two can be active.

See [issue #4620](https://github.com/atuinsh/atuin/issues/4620) for details.
