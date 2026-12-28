# Changelog

Each release's section is its notes on GitHub.

## 0.1.0 - 2026-12-28

The first release, for Linux and Windows.

- **Downloads your Steam games** by name, app id or store link, after logging in with a QR code or a password.
- **Knows your Steam Family:** the games it shares with you are in the list and download like your own.
- **Downloads from bundles too:** a zip, folder or lua script with depot keys and manifests, without a login.
- **Continues, repairs and updates** with the same command, and only fetches what is missing or changed.
- **Picks what makes one working game:** your system, one architecture, one language.
- **Every language at once** with `--lang all` or a list: a complete game per language, and what they have in common
  is downloaded only once.
- **Your login where you want it:** `steamgrab config <folder>` moves it, `--config <folder>` is for a single run.
- **Every byte is checked** against Steam's manifests before it is written.
- **`steamgrab update`** keeps the program itself up to date.
