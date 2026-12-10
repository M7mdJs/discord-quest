# Discord Quest Manager

Native Windows desktop UI (Rust + `egui`) to view all Discord quests, filter accepted quests, and run them automatically.

## Features

- View **All Quests** and **Accepted Quests** with live progress bars
- Supports `WATCH_VIDEO`, `WATCH_VIDEO_ON_MOBILE`, `PLAY_ON_DESKTOP`, and `PLAY_ACTIVITY`
- Runs quests in the background with a live log panel

## Build

Automated Windows `.exe` builds are configured in `.github/workflows/build.yml`. Download the `discord-quest-cli.exe` artifact from the **Actions** tab, or build locally with:

```powershell
cargo build --release
```
