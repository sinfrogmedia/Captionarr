<p align="center"><img src="ui/icon-192.png" width="96" alt=""></p>

# Captionarr

Finds, syncs and cleans up the subtitles of your [Jellyfin](https://jellyfin.org) movies and shows. One program for Windows
with its own window, and the same page on your phone.

* **Finds** a subtitle for videos without one: SubSource, OpenSubtitles, SubDL, Wyzie, Podnapisi, Gestdown, YIFY. A download
  only stays when it fits the video.
* **Looks after new episodes** if you switch that on: each new one gets a subtitle and a timing check by itself, and is tried again
  over a week when no subtitle is out yet.
* **Joins subtitles** for files that hold two or more episodes.
* **Uses what is already there**: a whole subtitle inside the video is taken first, so fewer downloads are needed.
* **Notices mixed-up episodes**: when a video carries another episode's name, it gets the subtitle that goes with what is said in it, and you are told which episode it really is.
* **Fixes the timing.** Against a subtitle inside the video, or against the voices. *Deep sync* writes down what is said and
  times every line by it, on your graphics card if it can.
* **Reads Blu-ray subtitles.** Those are pictures, which many TVs can't show. Captionarr turns them into text and asks you about
  the few words it isn't sure of. (English only for now.)
* **Checks with you, quickly.** When the timing is in doubt, it plays a few seconds with the line on screen. One tap says it's right.
* **Removes languages.** See which languages are inside your videos, and pick which sound and subtitles stay in the file.
* **Undo** for syncs, downloads and answers.

It never re-encodes. When it rewrites a video, picture and sound are copied as they are, and the copy is checked against the
original before it takes its place.

## Install

You need Windows 10 or 11 (64-bit) and a Jellyfin server.

1. Download `Captionarr-x.y.z-windows.zip` from [Releases](https://github.com/sinfrogmedia/captionarr/releases/latest). (The other
   file there is for the program's own updates.) Right-click it, choose **Extract All** and pick a folder of its own, for example
   `C:\Captionarr`. Keep the files together, and don't start it from inside the zip.
2. Start `captionarr.exe`. The program isn't signed, so Windows may say it protected your PC: click **More info**, then
   **Run anyway**. If the firewall asks, allow **private** networks only.
3. In **Settings → Jellyfin**, fill in the address of your server and an API key (in Jellyfin: Dashboard → API Keys → +).
4. In **Settings → Subtitles**, pick your language. In **Settings → Sources**, add the free keys you want to use. Podnapisi,
   Gestdown and YIFY work without one. Free accounts are enough:

   | Source | What it has | Free, per day | Where to get the key |
   |---|---|---|---|
   | SubSource | movies and shows | 7,200 searches and downloads together | an account at [subsource.net](https://subsource.net), then the API tab of the account page |
   | Wyzie | movies and shows | 1,000 searches and downloads together | [sub.wyzie.io/redeem](https://sub.wyzie.io/redeem), with a Gmail address |
   | SubDL | movies and shows | 2,000 searches, 50 downloads | an account at subdl.com, then [subdl.com/panel/api](https://subdl.com/panel/api) |
   | OpenSubtitles | movies and shows | 20 downloads | an account at [opensubtitles.com](https://www.opensubtitles.com), then its API page |

   The subtitle that fits the video best is always taken first. When two fit equally well, it comes from the site with the most
   downloads to spare. A site that has none left is still searched, so you can see whether it's worth trying again later.

The first start downloads ffmpeg (about 140 MB). Deep sync downloads its speech model the first time it's used. Looking into
every video of a big library takes a while, up to some hours; you can use Captionarr meanwhile, and what is inside each video
fills in as it goes.

If no window appears, Captionarr opens in your browser instead. Microsoft's
[WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/) brings the window back.

**Jellyfin in Docker, or on another computer?** Captionarr has to reach the same files, also when Docker runs on this very PC. In
**Settings → Folders**, write one line per library folder, Jellyfin's path first:
```
/data/movies = D:\Movies
/data/tv = \\server\tv
```

Closing the window keeps Captionarr running next to the clock. Right-click its icon to quit, or to have it start with Windows.

### On your phone
**Settings → Phone** shows the address to type into your phone's browser, on the same Wi-Fi. If it doesn't open, let
Captionarr through Windows Firewall for private networks.

**Set a password if others use your network.** Without one, anyone on it can open the page and delete subtitles. Put these two
lines into a file called `.env` next to `captionarr.exe` and restart:
```
CAPTIONARR_USERNAME=you
CAPTIONARR_PASSWORD=something-long
```
In Notepad, save it with "All files" as the type, or it becomes `.env.txt` (which works too). **Settings → Phone** says whether the
sign-in is on. Don't open the port to the internet.

## Updates
Captionarr looks for a new version twice a day and shows a line when there is one. It's only installed when you press
**Update**. You can switch the check off in **Settings → About and updates**.

## Good to know
* **Removing sound or subtitles from a video can't be undone.** Try it on one video first.
* The drive needs room for one extra copy of a video while it's rewritten.
* Subtitles can be in any of about 40 languages; the program itself is in English.
* Videos with only a picture subtitle are put in the queue *on hold* by themselves. Nothing happens to them until you start it.
* It talks to your Jellyfin, the subtitle sites you switch on, GitHub (ffmpeg, speech-to-text, updates) and Hugging Face (the
  speech model). Nothing else, and nothing about you is sent anywhere.
* To remove it: untick **Start with Windows**, quit, and delete its folder and the data folder below.
* Everything Captionarr keeps (settings, history, log) is in `%LOCALAPPDATA%\Captionarr`.
* Something wrong? [Open an issue](https://github.com/sinfrogmedia/captionarr/issues) with the message from the Queue page. The
  log is `captionarr.log` in that folder; look it over first, it names your videos.

<details><summary>All settings for <code>.env</code></summary>

Everything can be set on the Settings page. What is saved there wins over this file.
```
JELLYFIN_URL=http://localhost:8096
JELLYFIN_API_KEY=
SUB_LANGUAGE=en
OPENSUBTITLES_API_KEY=
OPENSUBTITLES_USERNAME=
OPENSUBTITLES_PASSWORD=
SUBDL_API_KEY=
WYZIE_API_KEY=
SUBSOURCE_API_KEY=
CAPTIONARR_USERNAME=
CAPTIONARR_PASSWORD=
CAPTIONARR_PORT=5895
# CAPTIONARR_UPDATE_REPO=off      never ask GitHub for updates
```
</details>

## Build it yourself
Written in Rust. On Windows: `cargo build --release`. From Linux: `rustup target add x86_64-pc-windows-gnu`, install mingw-w64,
then `cargo build --release --target x86_64-pc-windows-gnu`. Tests: `cargo test`. The page is plain HTML, CSS and JavaScript in `ui/`.

Next to the program belong `WebView2Loader.dll` and, for reading Blu-ray subtitles, a `tesseract` folder with `tesseract.exe` and
`tessdata/eng.traineddata`. What Captionarr is built with is listed in [THIRD-PARTY.md](THIRD-PARTY.md).
