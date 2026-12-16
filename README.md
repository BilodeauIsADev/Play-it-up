<p align="center">
  <a href="https://github.com/BilodeauIsADev/Play-it-up/releases">
    <img src="docs/images/banner-1920x800.png" alt="Play It Up: Live TV, movies and series from your IPTV provider." width="100%">
  </a>
</p>

<p align="center">
  <b>A desktop IPTV player for Xtream Codes accounts and M3U playlists.</b><br>
  Live TV, movies and series from your IPTV provider.
</p>

<p align="center">
  <a href="https://github.com/BilodeauIsADev/Play-it-up/releases"><img src="https://img.shields.io/badge/Download%20on-GitHub-181717?style=for-the-badge&logo=github&logoColor=white" alt="Download on GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-0078D6?style=for-the-badge&logo=windows&logoColor=white" alt="Windows">
  <img src="https://img.shields.io/badge/Linux-FCC624?style=for-the-badge&logo=linux&logoColor=black" alt="Linux">
  <img src="https://img.shields.io/badge/Made%20with-Rust%20%2B%20Slint%201.19-B7410E?style=for-the-badge&logo=rust&logoColor=white" alt="Made with Rust and Slint 1.19">
</p>

<p align="center">
  <img src="docs/screenshots/01-home.png" alt="Home with a live programme featured and the Continue Watching row" width="100%">
</p>

Add your Xtream Codes account or an M3U playlist, then browse live channels in a
programme guide, pick a movie, or work through a series season by season. Playback
runs on mpv inside the app window (or in mpv's own window if you prefer), so streams
that trip up browsers still play.

## Watch live TV

- **Guide.** Live TV lists your provider's categories with channel counts, next to a two-hour programme guide with a red line at the current time.
- **What's on.** The top of the page shows the programme on air, its time slot and the minutes left.
- **Guide or cards.** The grid button in the top bar swaps the guide for channel cards with a progress bar for each programme.
- **Channel strip.** In the player, the list button opens six neighbouring channels with what each one is showing. **Page Up** and **Page Down** change channel.

Programme information comes from your Xtream provider. M3U channels play without guide data.

## Movies and series

- **Browse.** Movies and TV Shows open with a featured title, category filters and a poster grid. Point at a poster to feature it.
- **Series.** A show's page lists its seasons, then each episode with its length and plot. **Play S1 · E1** starts the first episode.
- **Home.** Continue Watching first, then rows of movies, shows, live channels, sports and news.
- **Favorites and search.** The heart saves any channel, movie or show to **Favorites**. Search looks through channels, movies and shows as you type. The list button shows channels as guide rows instead of cards.
- **Sort.** The top-bar button cycles between the provider's order, A–Z and Z–A for channels, movies, shows, favorites and search results.

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/02-live.png" alt="Live TV guide with categories and the current-time line"></td>
    <td width="50%"><img src="docs/screenshots/03-movies.png" alt="Movies page with a featured title and the poster grid"></td>
  </tr>
  <tr>
    <td align="center"><i>The Live TV guide, two hours at a time.</i></td>
    <td align="center"><i>Movies with category filters.</i></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/04-series.png" alt="A series page with season tabs and episode cards"></td>
    <td><img src="docs/screenshots/05-player.png" alt="The player on a live channel with the channel strip open"></td>
  </tr>
  <tr>
    <td align="center"><i>A series page with its seasons and episodes.</i></td>
    <td align="center"><i>The player on a live channel, with the channel strip open.</i></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/06-search.png" alt="Search results split into channels and titles"></td>
    <td><img src="docs/screenshots/07-settings.png" alt="Settings with an Xtream source and an M3U source"></td>
  </tr>
  <tr>
    <td align="center"><i>Search across channels, movies and shows.</i></td>
    <td align="center"><i>Sources and player settings.</i></td>
  </tr>
</table>

The screenshots use a local test panel with generated artwork.

## The player

The controls fade after three seconds and come back when you move the mouse.
**Back** or **Escape** shrinks the video to a mini player in the corner while you
keep browsing. Click it to return to full size. **Stop** (the square, bottom right)
closes the player. Audio and subtitle tracks are in the two buttons at the top right.

| Action | Key |
| --- | --- |
| Play / pause | Space or K |
| Fullscreen | F, or double-click the video |
| Mute | M |
| Seek 10 seconds back / forward (movies and episodes) | ← / → |
| Volume down / up | ↓ / ↑ |
| Previous / next channel (live) | Page Up / Page Down |
| Leave fullscreen, then mini player | Escape |

## Set it up

Open **Settings** (the sliders at the top right) and pick **Add source**.

- **Xtream Codes.** Server URL, username and password. **Test** checks the login and the account status.
- **M3U URL.** A playlist link from your provider.
- **Country & language filter.** Limits every page to categories such as "US | Sports" or "EN ◉ Anime". Leave it empty to see everything.
- **Player.** Video in the app or in a separate mpv window, hardware decoding (**Auto**, **On**, **Off**), network cache, default volume, and a custom libmpv file if you need one.

Xtream passwords are kept in your system's keystore (Windows Credential Manager or
the Secret Service on Linux). When no keystore is available, the password is saved
in the settings file instead.

> [!NOTE]
> The Windows installer and the Linux AppImage ship libmpv with the app. A binary
> you build yourself uses the system's libmpv: `sudo apt install libmpv2` (Debian,
> Ubuntu), `sudo dnf install mpv-libs` (Fedora) or `sudo pacman -S mpv` (Arch).
> **Settings › Player** shows which libmpv was found.

## Updates

**Settings › Updates** checks GitHub Releases. The Windows installer and the Linux
AppImage can download a new version from there, then install it on restart or when
you quit.

Coming from 0.3.x? Your sources, passwords, favorites, watch history, filters and
player settings move over on first launch. One exception: on Linux desktops where
the old app kept its key in KDE Wallet, enter your Xtream passwords once more.

## Building from source

Play It Up is built with stable Rust (edition 2024) and Slint 1.19.

```sh
sudo apt install build-essential pkg-config libfontconfig1-dev libmpv2   # Linux build and runtime libraries
cargo run                                                                # run a debug build
cargo test                                                               # unit tests
cargo build --release                                                    # optimized build in target/release/
```

On Windows, put `libmpv-2.dll` from an [mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases)
`mpv-dev-x86_64` archive next to `play-it-up.exe`. Pushing a `v*` tag runs
[`.github/workflows/release.yml`](.github/workflows/release.yml), which builds the
Windows installer from [`packaging/windows/installer.nsi`](packaging/windows/installer.nsi)
and the AppImage with [linuxdeploy](https://github.com/linuxdeploy/linuxdeploy).

## Credits

Created in [T3 Code](https://t3.codes). The interface is built with
[Slint](https://slint.dev) under its royalty-free license, and video plays through
[mpv](https://mpv.io)'s libmpv. The Windows installer bundles `libmpv-2.dll` from
[shinchiro's builds](https://github.com/shinchiro/mpv-winbuild-cmake) and the AppImage
bundles Ubuntu's libmpv, both GPL-licensed; mpv's sources and licenses are at
[github.com/mpv-player/mpv](https://github.com/mpv-player/mpv). The typeface is
[Inter](https://rsms.me/inter/) under the OFL, included in [`ui/fonts`](ui/fonts/LICENSE.txt).
Play It Up itself is released under the MIT license.

<p align="center">
  <a href="https://slint.dev"><img src="https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png" alt="Made with Slint" height="60"></a>
</p>
