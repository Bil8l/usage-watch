# Usage Watch privacy notice

Usage Watch is a desktop widget maintained by [Bil8l](https://github.com/Bil8l). It uses existing sessions to display service limits. It does not require a Usage Watch account. Only run it in an OS profile whose linked accounts you are authorized to access.

## What the widget reads and sends

The default configuration enables the built-in providers. Discovery and refresh can happen at startup and while the app runs. Review **Settings → Accounts** to choose providers. Turning off a provider does not revoke a session or erase cached information.

| Integration | Local sources and activity | Connections |
| --- | --- | --- |
| Antigravity | Running applications, local service information and available account files | Local services and Google services for account, plan and quota information |
| Claude | Claude Code CLI, local credentials, Desktop session files and OS credential storage | The installed CLI and Anthropic usage and profile services |
| ChatGPT / Codex | Local sign-in records, usage and activity files | ChatGPT for limits, subscriptions and reset credits. Confirming a credit claim can consume a credit. |
| GitHub Copilot | Local Copilot settings or GitHub CLI authorization | GitHub API for plan and usage |
| Cursor | Local application database and session information | Cursor for usage and billing-cycle information |
| ACP agents | Installed commands, configuration, local logs and databases. Probing can run an installed agent. | ACP registry, icon hosts and any services contacted by the agent |
| Releases | Current version, OS and CPU are used to select an update | GitHub API and download hosts for release information and binaries |

An authenticated request may send a session credential, account identifier and request metadata to the relevant provider. Network services can see your IP address and request timing. Some local activity sources may contain conversation text. Usage Watch reads them to infer activity. Review provider and agent policies for their handling of requests. The widget has no Bil8l-operated collection server, product analytics or automatic crash uploads in this version.

Links open in your browser. Provider account links can include an email address to select the right account. A public issue can be seen by anyone. Never attach your configuration, session files, logs or unredacted screenshots. Use [private reporting](SECURITY.md) for security concerns.

## Local storage and retention

The app folder is `%USERPROFILE%\.config\LiveUsageWatch` on Windows and `~/.config/LiveUsageWatch` on macOS and Linux.

- Settings, account names, plan and renewal information, quota snapshots, rate history, agent discovery, icons and runtime events can persist on disk. The runtime log is size-limited. Keep the whole directory private.
- The account registry protects saved tokens using Windows DPAPI or an encryption key kept in macOS Keychain or Linux Secret Service. Other files can contain readable personal information. Avoid placing tokens directly in configuration files.
- Versions through 1.5.2 can leave a readable Claude Desktop credential cache. The revised build stops using it and attempts to remove the old file on startup. See [removal instructions](UNINSTALL.md) for older installations and cleanup failures.
- The OS and embedded browser can keep separate caches. Updates may temporarily stage binaries beside the application. Removing the program alone can leave data in place. [Uninstall and remove local data](UNINSTALL.md).

Optional project links lead to independent services. GitHub handles downloads and reports under its [privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement). If you follow a donation link, [Ko-fi](https://ko-fi.com/privacy) handles that visit. No donation is required.
