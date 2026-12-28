<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/banner-light.svg">
    <img src="docs/banner-dark.svg" alt="SteamGrab: your Steam games, on any drive" width="100%">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/elpideus/steamgrab/releases/latest"><img src="https://img.shields.io/github/v/release/elpideus/steamgrab?label=release&color=F5B83D" alt="Latest release"></a>
  <a href="https://github.com/elpideus/steamgrab/actions/workflows/ci.yml"><img src="https://github.com/elpideus/steamgrab/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/elpideus/steamgrab?color=36B39B" alt="GNU General Public License v3"></a>
</p>

SteamGrab downloads the games you own on Steam into any folder you like: a second drive, another
computer, a USB stick. It is one program of about 1.5 MB for Linux and Windows, with nothing to install
and no Steam client needed for the download.

<p align="center">
  <img src="docs/terminal.svg" alt="Terminal: steamgrab downloads Among Us, 716 MB, in 25.5 seconds" width="860">
</p>

- **Easy.** Scan a QR code with the Steam app, then ask for a game by its name.
- **Fast.** 24 connections at once, and it unpacks and checks well over 1 GB per second on a desktop
  PC. Your internet connection or your drive is the limit.
- **Picks up where it left off.** The same command continues, repairs or updates a game, and fetches only
  what is missing or changed.
- **Careful.** Every piece is checked against Steam's own checksums before it is written.

## Made for cartridges

SteamGrab exists because of a small project: USB sticks in 3D-printed shells shaped like old-school game
cartridges, with one game on each. Plug a cartridge in, start the game from it, play.

```
steamgrab "among us" -o /media/cartridge
```

**The game still belongs to your Steam account.** SteamGrab changes nothing about a game or its copy
protection. A game that relies on Steam needs Steam installed, running and signed in to an account that
owns it, whether it starts from your library or from a cartridge.

Tips for a stick of your own:

- Format it as **exFAT**. Windows and Linux both read it, and unlike FAT32 it takes files over 4 GB.
- Add `--os windows` if the cartridge should also work on Windows PCs. Otherwise SteamGrab on Linux picks
  the game's Linux version when there is one.
- To update the game later, run the same command again with the stick plugged in.

## Download

| Your computer | File |
| --- | --- |
| **Windows** 10 or 11, 64-bit | [steamgrab.exe](https://github.com/elpideus/steamgrab/releases/latest/download/steamgrab.exe) |
| **Linux**, 64-bit (x86) | [steamgrab-linux-x86_64](https://github.com/elpideus/steamgrab/releases/latest/download/steamgrab-linux-x86_64) |

These links always give the newest version. All of them, with what changed and their checksums, are on the
[releases page](https://github.com/elpideus/steamgrab/releases).

**Windows:** put `steamgrab.exe` in a folder, right-click an empty spot there and choose **Open in
Terminal**. SteamGrab is a command-line program, so double-clicking it does nothing useful. In
PowerShell, write `.\steamgrab.exe` where this page says `steamgrab`.

> [!NOTE]
> The program is not signed with a paid certificate, so Windows may say that it "protected your PC". Choose
> **More info**, then **Run anyway**.

**Linux:** these two lines put it in `~/.local/bin`:

```bash
curl -fL --create-dirs -o ~/.local/bin/steamgrab https://github.com/elpideus/steamgrab/releases/latest/download/steamgrab-linux-x86_64
chmod +x ~/.local/bin/steamgrab
```

If your shell then does not find `steamgrab`, add `~/.local/bin` to your `PATH`. It runs on any distribution
with glibc 2.35 or newer, such as Ubuntu 22.04, Debian 12 and SteamOS 3.

## Getting started

```
steamgrab login              scan the QR code with the Steam app on your phone
steamgrab list               the games you own
steamgrab "among us"         download one
```

The game goes into a new folder with its name, or wherever `-o` says. If the download stops, run the same
command again.

| Command | What it does |
| --- | --- |
| `steamgrab <game>` | Downloads a game: part of its name, its app id, or its link in the Steam store |
| `steamgrab <file or folder>` | Downloads from a [bundle](#bundles), without a login |
| `steamgrab info <game>` | Shows what a game consists of, without downloading it |
| `steamgrab list [text]` | Lists your games, or those whose name contains the text |
| `steamgrab login [user]` | Logs in with a QR code, or with a password and Steam Guard |
| `steamgrab logout` | Forgets the login, and tells Steam to end it |
| `steamgrab update` | Gets the newest SteamGrab. `upgrade` does the same |
| `steamgrab update --check` | Only says whether there is a newer one |

<details>
<summary><b>All options</b></summary>

| Option | |
| --- | --- |
| `-o`, `--out <folder>` | Where to put the game |
| `--os <name>` | `windows`, `linux` or `macos`. Default: this system, or Windows if the game has no version for it |
| `--arch <32\|64>` | Default: 64 if the game has it |
| `--lang <name>` | Default: `english` |
| `--branch <name>` | A beta branch, as listed by `steamgrab info`. Branches with a password are not supported |
| `--depot <id,...>` | Exactly these depots |
| `--manifest <id>` | An older version. Needs a single `--depot` |
| `--all` | Every depot, for all systems and languages |
| `--low-violence` | Include the low violence version |
| `--only <pattern>` | Only matching files, such as `'*.exe'` or `'data/*'`. Can be repeated |
| `--verify` | Check every file, even if the last run finished |
| `-j`, `--jobs <n>` | Connections. Default: 24 |
| `--cdn <host>` | Use this content server, for example a LAN cache |
| `--https` | Fetch the pieces of a game over HTTPS as well. They are checked either way |
| `--offline` | Do not ask Steam which depots of a bundle fit together |

</details>

## Bundles

SteamGrab also downloads from a lua script with depot keys and its `.manifest` files, exported from your own
account: as a `.zip`, a folder, or the `.lua` file with the manifests next to it.

```
steamgrab 12120.zip
```

This needs no login. If a manifest is missing, SteamGrab gets it with your account. A script that names no
manifest gets the current version of the game.

## Good to know

**Which parts of a game does it download?** Those that make up one working installation: one system, one
architecture, one language, without the low violence version and whatever Steam marks as optional. It lists
everything it skips and why, and the options above override each choice.

**Where is my login kept?** In `~/.config/steamgrab` on Linux and `%APPDATA%\steamgrab` on Windows, as a token
like the one Steam's own client keeps. Your password is never stored. Treat the file like a password, and don't
share it.

**Is the connection secure?** Logins, manifests and SteamGrab's own updates only travel encrypted. The pieces of
a game come over plain HTTP, as in Steam's own client, and are checked before they are written. `--https`
encrypts those too.

**Will it delete my saves or mods?** Updating a game replaces changed files and removes those the new version no
longer has. SteamGrab leaves alone every file it did not install. It keeps its list in a small `.steamgrab`
folder inside the game's.

**How does `steamgrab update` work?** It downloads the newest release from this page, compares its checksum, and
starts it once to be sure that it runs on your computer. Only then does it take the old one's place.

**Something else?** [Open an issue](https://github.com/elpideus/steamgrab/issues) and describe what happens.

## Building

You need [Rust](https://rustup.rs) and a C compiler. On Windows that is the Visual Studio Build Tools.

```
cargo build --release        # target/release/steamgrab
cargo test                   # add `-- --include-ignored` for the tests that talk to Steam
```

<details>
<summary><b>The Windows version from Linux, and releases</b></summary>

With `clang`, `lld` and [cargo-xwin](https://github.com/rust-cross/cargo-xwin), Linux builds both versions:

```
rustup target add x86_64-pc-windows-msvc
scripts/dist.sh              # dist/steamgrab and dist/steamgrab.exe
```

GitHub builds the releases (`.github/workflows/release.yml`). Describe the new version in
[CHANGELOG.md](CHANGELOG.md), commit, and run:

```
scripts/release.sh 0.2.0
```

Or draft a release on GitHub with a new tag such as `v0.2.0`. Either way the programs are added to it a few
minutes later, and `steamgrab update` finds them.

The pictures on this page come from `docs/art/build.py`.

</details>

### How it is put together

It is small because it does nearly everything itself: Steam's protocol, the unpacking and the decryption are
written for this program. The only libraries are `rustls`, `ring` and `webpki-roots`, because TLS is not
something to improvise.

| Path | Contents |
| --- | --- |
| `src/main.rs` | Commands, options and the order of events |
| `src/download.rs` | Bringing a folder in line with a game: checking, reusing, fetching, writing |
| `src/cm.rs`, `src/auth.rs` | The connection to Steam, and logging in |
| `src/app.rs`, `src/manifest.rs`, `src/bundle.rs` | What a game consists of, and which parts to take |
| `src/http.rs`, `src/tls.rs` | HTTP with pipelining, and TLS |
| `src/update.rs` | `steamgrab update` |
| `codec/` | AES, SHA-1, RSA, zstd, LZMA and deflate |

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

SteamGrab is not affiliated with Valve. Steam is a trademark of Valve Corporation. Download only games you own,
and mind the [Steam Subscriber Agreement](https://store.steampowered.com/subscriber_agreement/).
