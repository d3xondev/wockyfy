<p align="center"><img src="assets/icon.png" width="96" alt=""></p>

<h1 align="center">WOCKYFY</h1>

<p align="center">
Lightweight music player written in Rust.<br>
No Spotify Premium required · No login required · No ads · Open source
</p>

<p align="center"><img src="docs/preview.png" alt="WOCKYFY preview"></p>

## Features

- Import **Spotify tracks, public playlists and albums** by pasting a link
- Play **local music folders**
- Make playlists that mix local files and imported songs
- Liked Songs, shuffle, repeat, search
- Blurred cover backdrop and a live sound visualiser
- Runs on Linux and Windows, uses about 150 to 300 MB of RAM

## Install

Download the latest build from [Releases](../../releases), or build it yourself (see below).

Install [spotDL](https://github.com/spotDL/spotify-downloader) and FFmpeg for
Spotify imports. WOCKYFY uses the public Spotify link for metadata and passes
the individual track URL to spotDL for audio. Local folders work without
either tool. No login, browser cookies or Premium subscription is required.

spotDL searches other audio services, including YouTube Music. WOCKYFY
checks the recording against a public Spotify sample and compares the
duration before saving it. A song stays unavailable if no sample is available
or the recording fails those checks.

## Using your library

Paste a Spotify link or URI in the bottom-left box and press Enter. Individual
tracks go into **Imported Songs**. Importing the same track again updates its
details without adding a duplicate.

Use **+ New playlist** in the sidebar, or click **+** beside any song to
choose a playlist or create one with that song. Right-click a song in your
playlist to remove it. Your playlists are saved on this computer. They use
the original file or cached song, so keep local files in place.

Either shuffle button changes the active queue immediately. The current song
keeps playing. Turn shuffle off to continue in playlist order.

## When a song is unavailable

**Finding audio** counts pending searches. An **!** beside a song means WOCKYFY
could not prepare full audio. Hover over the row to see why. Click the song to
retry it, or use **Retry** in the sidebar for the whole library. A shared
VPN address can trigger verification on spotDL's audio providers. WOCKYFY
uses your system connection and never changes your VPN settings.

If an old download plays the wrong song, right-click it and choose **Wrong
song? Retry with spotDL**. The player moves the old file into
`audio/rejected/` in its cache before looking for a verified replacement.
This affects every playlist that uses that Spotify track ID. Local files
are left alone.

Right-click a song and choose **Play Spotify preview** to hear a short sample
when Spotify offers one. The preview plays once and stays separate from cached
full songs. **Open in Spotify** opens the original track in your browser.

If you have the missing recording, run
`wockyfy match "<Spotify track link>" "<audio file or track URL>"`.
The second argument can be a local audio file, a public SoundCloud track or
a Bandcamp track. WOCKYFY checks the duration and compares the recording
with a public Spotify sample. This requires an available sample. The source
file and Spotify playlist stay unchanged.

For a shorter local mix, run
`wockyfy match --offer-edit "<Spotify track link>" "<audio file>"`.
Right-click the song and select **Use short edit** to start using it. Until
then, WOCKYFY keeps looking for the full recording. Selected edits are
labelled **Alternate** and show their actual playing time.

## Build and run

    cargo build --release
    ./target/release/wockyfy

WOCKYFY looks for `spotdl` (`spotdl.exe` on Windows) in its data directory
under `bin`, beside the player, then on PATH. Use spotDL 4.6 or a compatible
version. Place FFmpeg beside the player or on PATH. Only the optional
`match` command for a SoundCloud or Bandcamp URL needs a separate `yt-dlp`
executable.

CLI helpers:
- `wockyfy import <spotify link | /local/folder> ...`: import tracks, playlists, albums or folders
- `wockyfy cache`: download every Spotify song now
- `wockyfy probe`: check that every song file decodes

## How it works

- `library.rs` reads tracks, albums and playlists from Spotify's public embed pages
  (`open.spotify.com/embed/<type>/<id>`, JSON in `__NEXT_DATA__`). Track covers
  come from `open.spotify.com/oembed`. Local folders are read with lofty.
  The library is saved as JSON in `dirs::data_dir()/wockyfy/library.json`.
- `fetch.rs` runs spotDL in a temporary directory for each missing track.
  `fingerprint.rs` compares changes in the audio spectrum across three
  sections of the Spotify sample. Verified files are cached at
  `dirs::cache_dir()/wockyfy/audio/<spotify track id>.m4a`.
- `covers.rs` loads covers off the UI thread and makes the blurred backdrop and
  the accent colour.
- `viz.rs` copies the playing samples (Tap) into a ring buffer, then runs an
  FFT into bands for the bar visualiser.
- `queue.rs` tracks playback order, shuffle and changes to the active playlist.
- `app.rs` holds the player state and UI, and `ui.rs` the drawing helpers and icons.

## Windows

Builds and runs natively on Windows 10/11 (MSVC toolchain):

    cargo build --release
    target\release\wockyfy.exe

What the port changed:
- `fetch.rs` starts spotDL without a console window. Put `spotdl.exe` in
  `%APPDATA%\wockyfy\bin`, beside `wockyfy.exe`, or on PATH.
- `main.rs`: no fontconfig on Windows. Segoe UI and Segoe UI Symbol are always
  loaded as fallbacks; for other characters (CJK, Korean, Indic, ...) a list of
  fonts that ship with Windows is checked glyph by glyph (`ttf-parser`), including
  faces inside `.ttc` collections (stored as `path|index`).
- `main.rs`: the exe is a GUI app (`windows_subsystem = "windows"`), so no
  console opens with it. The CLI helpers (`import`, `match`, `cache`, `probe`) attach to
  the terminal they're started from. In PowerShell, pipe them to keep the prompt
  waiting for them: `.\wockyfy.exe cache | Out-Host`.
- `library.rs` `local_folder()`: the import box and `wockyfy import` accept Windows
  paths (`C:\Music`, `\\nas\music`, `"D:\My Songs"` as copied by Explorer's
  "Copy as path"), as well as `~\Music`.
- `build.rs` + `assets/icon.ico`: embeds the icon in `wockyfy.exe`.
- Data: `%APPDATA%\wockyfy\library.json`; cache (songs, covers):
  `%LOCALAPPDATA%\wockyfy\`.
- If the build fails with linker error LNK1104 in a deeply nested folder, the
  path is over Windows' 260-character limit: set `CARGO_TARGET_DIR` to a short
  folder such as `C:\wockyfy-target`.

Fonts: Inter (SIL Open Font License, `assets/Inter-LICENSE.txt`).
