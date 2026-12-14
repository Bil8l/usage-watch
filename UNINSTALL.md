# Uninstall Usage Watch

Turn off launch at login in Preferences and quit from the tray or menu bar. Hiding the window leaves the app running. Skip the data cleanup section if you plan to retain settings.

| Installation | Remove the application |
| --- | --- |
| Windows portable | Delete the UsageWatch.exe copy you installed and any shortcuts you created. |
| macOS | Move UsageWatch.app from Applications to the Trash. Check for a leftover `~/Library/LaunchAgents/com.usagewatch.app.plist`. |
| Arch or CachyOS | Run `sudo pacman -R usage-watch`. |
| Debian or Ubuntu | Run `sudo apt remove usage-watch`. |
| Fedora or openSUSE | Run `sudo dnf remove usage-watch` or `sudo zypper remove usage-watch`. |
| Linux per-user install | Remove `~/.local/bin/UsageWatch`, `~/.local/share/applications/usage-watch.desktop` and `~/.local/share/icons/hicolor/256x256/apps/usage-watch.png`. |

Review Linux startup entries under `$XDG_CONFIG_HOME/autostart` or `~/.config/autostart` for `usage-watch.desktop`. On Windows, check Startup Apps for Usage Watch.

## Optional data cleanup

**This permanently removes local preferences, account records and usage history.** Only remove Usage Watch’s own files. Leave the original AI apps, their credentials and their configuration directories alone.

1. Locate `%USERPROFILE%\.config\LiveUsageWatch` on Windows or `~/.config/LiveUsageWatch` on macOS and Linux. To clear only the legacy Claude cache, remove just `cache/claude_desktop_token.json` inside that folder. Old builds can recreate it. For a full reset remove the Usage Watch folder.
2. On Windows, remove the app-specific browser profile at `%LOCALAPPDATA%\UsageWatch\WebView2` if present.
3. Only after discarding saved accounts, remove the matching vault item if desired. In Keychain Access look for service `UsageWatch`, account `token-vault-key`. In Linux Passwords and Keys look for `Usage Watch Account Vault` with application attribute `usage-watch-vault`. Deleting this key can make saved accounts in backups unreadable.
4. Check the Trash or Recycle Bin and any personal backups separately. Local deletion does not remove provider accounts, GitHub reports or records stored by third parties.
