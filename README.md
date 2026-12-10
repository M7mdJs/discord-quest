# Discord Quest Manager

Native Windows desktop app (Rust + `egui`) built to view, accept, and complete Discord Quests—fully compatible with **Discord Phoenix** (the native Rust Discord client) as well as standard Discord Desktop.

## Why?

Discord Phoenix does not use Electron or Chromium DevTools, so browser console quest scripts (`webpackChunkdiscord_app`) no longer work. **Discord Quest Manager** runs natively as a standalone Windows UI and communicates directly with Discord's quest endpoints using your local session token.

## Features

- **Works with Discord Phoenix & Discord Desktop**: Auto-detects and decrypts your local client token (or lets you paste one manually).
- **Quest Categories & Sorting**: Filter across **All**, **Accepted**, **Video**, **Available**, and **Completed** tabs, filter by **All Types / Video Only / Game Only**, search by name, and sort by **Active First**, **Progress %**, **Shortest**, or **Name A-Z**.
- **Clear Quest Type Badges**: Instantly see whether each quest is `VIDEO`, `GAME`, `STREAM`, or `ACTIVITY`, along with its reward and live progress bar.
- **Adjustable Video Playback Speed**: Choose `1x`–`5x` playback speed for `WATCH_VIDEO` and `WATCH_VIDEO_ON_MOBILE` quests.
- **Accept & Stop Anytime**: Enroll in available quests with one click and stop any running quest cleanly.
- **Quest Thumbnails & Activity Log**: Automatically fetches quest artwork and logs progress updates in real time.

## Download

Pre-built Windows binaries (`discord-quest.exe`) are generated automatically via `.github/workflows/build.yml`. Open the **Actions** tab on GitHub and download the latest `discord-quest-win-x64` artifact.

## Build from Source

```powershell
cargo build --release
```
