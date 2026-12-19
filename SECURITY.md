# Security Policy

## What Stinkshot Promises

- Captures never leave your PC. There are no upload targets, share targets, accounts or
  telemetry, and there never will be.
- The only network request is the update check. It is off by default. When on, it makes plain
  HTTPS GETs to stinkshot.com (`/release/stinkshot-release.json` and its signature) at most
  once a day, and sends nothing beyond what any GET carries (a `Stinkshot/<version>`
  User-Agent).
- The update check trusts version info only after verifying its minisign (Ed25519) signature
  against a public key built into the app (during a key rotation, the current key or the next
  one; see `docs/RELEASING.md`). From 0.1.7 on, signed version info that carries an expiry
  date is refused once that date has passed, so an old copy replayed by someone in the middle
  cannot hide newer releases for long.
- Update Now runs only when you click it or run `stinkshot update`. It downloads the setup.exe
  named in the signed release info, from stinkshot.com/download only. It runs the file only if
  its size and SHA-256 match the signed info. Otherwise it deletes the file and opens the
  download page. Portable and dev builds only ever get the download page.

These are security bugs: anything that breaks a promise above, anything that lets another
program or web page read captures through Stinkshot, and a redaction that leaves the original
pixels in the exported image.

Known and documented: with Keep Editable Originals on, an editable copy of an annotated capture
is kept in `<history folder>\.stinkshot\edit`. Redactions are applied to it, but what other
annotations cover is kept. See Redaction and Editable Originals in `README.md`.

## Hardening Notes

- Commands from a second launch (`stinkshot region` while the tray app runs) reach the running
  copy as a window message. Only a copy running the same exe gets them, and only processes
  at the same or a higher integrity level can send them (the app runs as the invoking user and
  keeps Windows' default message filter).
- Show Key Presses (off by default) only ever draws shortcuts (a key with Ctrl, Alt or Win)
  and command keys such as Enter, Esc, Tab, the arrows and F-keys. Typed text, Shift with a
  letter and AltGr characters are never drawn, and nothing is drawn while a password field
  has focus (UI Automation `IsPassword`).
- History only opens, shows or deletes image, video and GIF files directly inside the history
  folder, whatever its index says.
- Stinkshot opts its exe out of Windows Error Reporting for the current user
  (`WerAddExcludedApplication`, no admin), because a crash or hang dump can hold screen
  pixels. Crashes are still written to Stinkshot's own log. In the Microsoft Store build the
  opt-out may not take effect (Windows can keep a packaged app's registry writes private to
  the package).
- Environment variables a release build reads: `STINKSHOT_PROFILE` (a separate profile with
  its own settings and history) and `STINKSHOT_LOG` (log level). Test hooks
  (`STINKSHOT_TEST_*` and the others in `crates/core/src/devhooks.rs`) exist only in debug and
  soak-test builds.

## Supported Versions

Only the latest release gets fixes.

## Reporting a Vulnerability

Email the maintainer at christian@mccullough.dev. Do not open an issue: issues on the
repository are public.

Include the Stinkshot version (`stinkshot --version`), Windows version, and steps to reproduce.
You should get an answer within a week. Fixed issues are credited in CHANGELOG.md unless you
ask otherwise.

## Verifying a Download

Every release ships `SHA256SUMS` and `SHA256SUMS.minisig`. With
[minisign](https://jedisct1.github.io/minisign/):

```
minisign -Vm SHA256SUMS -P RWTE7V3r/tZ6fvLyh8ogBGNOfoqPVxSLzjtHC927dYv0F7XPXMgCNMA6
```

That key signs 0.1.9 and later. Releases up to 0.1.8 were signed with the key before it:
`RWSgFp6pSQuSoo99V89nCiRKQ+SToPCxbnLeyViYxFzzfnbNKV77DFH3`.

then compare the file's hash (`Get-FileHash <file>` in PowerShell) with its line in
`SHA256SUMS`. The same key is in `crates/app/assets/release-key.pub`.

Releases may also be Authenticode-signed. An unsigned build is not a tampered one. Check the
minisign signature either way.
