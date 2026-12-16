# Usage Watch Sparkle rehearsal

This private test uses two ad hoc signed app bundles, versioned 1.6.1 and 1.6.2 for testing only. It uses a disposable Ed25519 key, a signed appcast, a signed ZIP, and Sparkle 2.11.0. No Apple Developer membership or production signing key is used.

## On a Mac

Use a writable project copy with the Xcode command line tools, stable Rust, and Python 3.10 or newer. Run from the directory containing Cargo.toml.

```sh
python3 -m venv .scratch/sparkle-venv
source .scratch/sparkle-venv/bin/activate
python -m pip install 'cryptography>=40'
python scripts/sparkle-lab.py --self-test
python scripts/sparkle-lab.py
```

Keep the terminal open. The script checks the SDK digest, builds both apps, starts an HTTP server on 127.0.0.1, and launches the older copy in About. If needed, choose **Check for updates**. Sparkle controls its own prompts. Note whether macOS asks for approval or an administrator password. A successful installation prints **Confirmed updated app launched** after a new process reports its version and the installed bundle matches.

Quit Usage Watch Lab, stop the server with Ctrl+C, then run the negative test.

```sh
python scripts/sparkle-lab.py --tamper
```

The test serves a changed archive with the original signature. Expect a verification error and the old version to remain installed. A failed download by itself does not prove signature rejection. If a new version launches, the test fails. Quit the lab before starting another run.

## Scope

The portable self-test only exercises the local feed, transport and Python signature verifier. Native Sparkle behavior requires the Mac run. The lab disables account polling, analytics configuration and login registration. Each run creates a test directory in ~/Applications/Usage Watch Tests. Lab settings and runtime.log are in ~/.config/UsageWatchSparkleLab. The private key stays in memory only. The app cannot use a future production feed or update the public installation.

The trial does not reproduce downloading a quarantined release through a browser. Before rollout, separately test a normal download on a clean Mac, relaunch after approval, and updating from a standard account. Keep the manual installer available. A production feed would require a durable, securely backed up key and an HTTPS endpoint.
