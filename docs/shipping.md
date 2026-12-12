# Shipping a game

This page follows a game from **File → Export Game…** to players' machines:
what the exported files are, how to give the game its icon and publisher,
how to share it (a zip, itch.io), and what Windows, macOS and Steam expect
(including achievements, stats and leaderboards through Steamworks).
How exporting itself works (players for each system, native scripts, game
size) is in [Exporting in detail](editor-reference.md#exporting-in-detail).

## Before you export: Project Settings

**File → Project Settings…** holds everything about the game that is not a
scene or a script. It has four tabs, also reachable over RPC
(`project.settings` / `project.set_settings`, see [rpc.md](rpc.md)):

| Tab | Settings |
|-----|----------|
| **General** | Game name (the window title and the executable's name), version, **Company** and **Copyright** (shown in the Windows executable's *Properties → Details* and the macOS app's *Get Info*), and what Escape does. |
| **Window** | How the game starts: **Windowed**, **Fullscreen (borderless)** (covers the screen at the desktop resolution; what most games call fullscreen) or **Exclusive fullscreen** (switches the monitor to the chosen resolution, borderless where the system does not allow it). The window size or resolution with common presets, **Resizable**, **Vsync**, and **Run in background** (off: the game and its sounds pause while another window has the focus). Scripts can still change the mode, size and vsync at run time (`display.*`). |
| **Icon** | A square PNG (256×256 or larger is best). The preview shows it at 16, 32, 64 and 256 pixels, as the system will. Without one the game uses Ember's flame. |
| **Splash Screen** | An optional image and/or **Made with Ember**, its duration (0.5 to 10 seconds) and background colour, with a preview laid out exactly as the game draws it. |

The icon is used everywhere the system shows the game:

* **Windows**: written into the `.exe` itself (Explorer, the taskbar,
  Alt+Tab, shortcuts), together with the version details. Ember does this
  in pure Rust, so exporting for Windows from Linux or macOS brands the
  executable too.
* **macOS**: `<game>.app/Contents/Resources/<game>.icns`, named by the
  app's `Info.plist` (Finder, the Dock).
* **Linux**: `<game>.png` and `<game>.desktop` next to the executable.
  The running window also carries the icon and is named after the
  executable, which the `.desktop` entry matches (`StartupWMClass`), so
  docks show the right icon once the entry is installed: copy
  `<game>.desktop` to `~/.local/share/applications/` and `<game>.png` to
  `~/.local/share/icons/` (or keep the `.desktop` file next to the game
  and double-click it; it starts the executable beside it).

**When the game's clock starts.** The exported game does not count the time
its window takes to open and its first frame takes to draw: scripts get
`on_start` and a first frame with no time passing, and `time` starts at zero
with the first frame on screen. With a splash screen, the game starts when
the splash ends (a key or click skips it after a moment) while the splash
fades out over it. A frame in which the game switched scenes does not count
either, so loading a level does not eat into a countdown.

**A start menu.** Players expect a game to open on a title screen rather than
drop them straight into the level. **Create → Gameplay → Title Screen**
adds one: the game's name, **Play**, **Options** (a volume slider kept for
the next time the game runs) and **Quit**, usable with the mouse, the
keyboard and a gamepad, with the level paused behind it until Play.

## Sharing the game

**A zip.** On the export result page, **Create .zip** packs exactly the
exported game (executable, `.pak`, the native scripts library if any; or
the whole macOS app) into `<game>-<system>.zip`, with the executable
permission recorded so it starts after unzipping on any system.
`ember-editor export … --zip` does the same from the command line. Players
unzip it and start the game; nothing else needs installing (no runtimes,
no redistributables).

**itch.io** is the easiest place to put a first game online:

1. Create an account and **Upload new project** on
   [itch.io](https://itch.io/game/new). Set *Kind of project* to
   *Downloadable*.
2. Under *Uploads*, upload each zip and tick its platform (Windows, macOS,
   Linux). itch.io shows players the right one.
3. Set the price (or *No payments*), visibility to *Public*, and save.

**butler**, itch.io's upload tool, uploads only what changed and keeps
versions. Install it from [itch.io/docs/butler](https://itch.io/docs/butler/)
(or let the itch app install it). It needs your itch.io login, one of:

* an **API key** pasted on the export result page (itch.io → Settings →
  API keys → *Generate new API key*; the page's **Get a key** link opens
  it). **Save key** keeps it in the project, in `.ember/itch_api_key`:
  readable by you only, listed in `.ember/.gitignore` so it is never
  committed, never exported with the game and never logged. Butler gets it
  as `BUTLER_API_KEY`; **Forget key** deletes it.
* `butler login`, once in a terminal (butler keeps that login; Ember never
  reads it), or `BUTLER_API_KEY` in the environment.

Then the export result page offers **Upload to itch.io**: type your project
as `your-name/your-game` (remembered per project) and it runs

```sh
butler push <export folder> your-name/your-game:<windows|linux|mac> --userversion <version>
```

in the background, with a progress bar from butler's output; a failed
upload shows butler's last line. Each platform goes to its own channel
(`windows`, `linux`, `mac`), so exporting and uploading each target fills
the game page's downloads. Without butler, or without a login, the page
says what to do instead. The editor never uploads anything unless you click
**Upload**. Agents do the same over RPC: `export.itch_set_key`,
`export.itch_push` and `export.itch_push_status` ([rpc.md](rpc.md)).

## Shipping on Windows

**What to ship.** The export folder: `<game>.exe`, `<game>.pak`, and
`<game>_scripts.dll` when scripts were compiled to native code. The player
only uses DLLs that come with Windows 10 and 11 (and the GPU driver), so
there is nothing else to install. Release players use the GUI subsystem: no
console window opens behind the game. Players' saves, settings, logs and
crash reports go to `%APPDATA%\Ember\<identifier>\`.

**SmartScreen.** A browser marks downloaded files (and the files unzipped
from a downloaded zip) as coming from the internet. Starting an unsigned
`.exe` marked like that shows *"Windows protected your PC"*; players click
**More info → Run anyway**. Tell them so on your download page, or sign the
executable:

* A code-signing certificate from a certificate authority, or Microsoft's
  Azure Artifact Signing (formerly Trusted Signing) service, signs the
  game as you. SmartScreen still learns a new certificate's reputation
  from downloads over time; signing removes the *"Unknown publisher"* and
  lets that reputation build.
* Sign **after** exporting: Ember writes the icon and version details into
  the executable, which would break an existing signature, so it refuses to
  re-brand a signed player. Export, then sign the exported `.exe` (and the
  scripts `.dll` if there is one).
* On Windows, with the Windows SDK's `signtool`:

  ```bat
  signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /f cert.pfx /p <password> my-game.exe
  ```

* On Linux or macOS, with `osslsigncode` (`apt install osslsigncode`,
  `brew install osslsigncode`):

  ```sh
  osslsigncode sign -pkcs12 cert.pfx -pass <password> -n "My Game" \
      -t http://timestamp.digicert.com -h sha256 \
      -in my-game.exe -out my-game-signed.exe
  ```

  Check it with `osslsigncode verify my-game-signed.exe`, then rename it
  back to `my-game.exe` (the `.pak` is found by the executable's name).

Games installed through Steam or the itch app are not marked as downloaded,
so SmartScreen does not stop them.

**Trying a Windows export without Windows.** Wine runs exported games on
Linux (`wine my-game.exe`), with Vulkan through the GPU's driver. The
automated check `cargo test -p ember-runtime --test windows_export --
--ignored` exports the starter game for Windows with an icon and publisher,
reads the resources back and plays it under Wine.

## Shipping on macOS

**What to ship.** The app, `<game>.app` (zip it with **Create .zip**, which
keeps the executable permission). Inside: `Contents/MacOS/<game>` (the
player), `Contents/Resources/<game>.pak` and `<game>.icns`, and
`Contents/Info.plist` with the game's name, version and copyright. Players'
saves, settings and logs go to `~/Library/Application Support/Ember/<identifier>/`.

**Which Macs.** A player built on an Apple-silicon Mac runs on M1 and
later. With both Apple Rust targets installed on the building Mac
(`rustup target add x86_64-apple-darwin aarch64-apple-darwin`),
`tools/build_dist.py --mac-host` makes a universal player that runs on
Intel Macs too.

**Exporting from Linux or Windows.** Editor packages built with
`tools/build_dist.py --mac-host <your Mac>` carry a macOS player, so the
export dialog offers macOS like any other system. Two things need a Mac
and are reported on the result page: scripts are not compiled to native
code (they run in the interpreter and JIT; export on a Mac for native
scripts), and the app is not signed.

**Signing.** macOS refuses downloaded apps that are not signed.

* Exported on a Mac, the app is signed *ad hoc* (`codesign -s -`)
  automatically. Players who download it confirm it once: Control-click
  the app and choose **Open**, or **System Settings → Privacy & Security →
  Open Anyway**.
* Exported elsewhere, sign it on any Mac before sharing:
  `codesign --force --deep -s - my-game.app` (then zip it there, or
  export the zip again from the signed app). Without that, players have to
  run `xattr -dr com.apple.quarantine my-game.app` first.
* To open without any prompt, sign with an Apple Developer ID and notarize:
  `codesign --force --deep --options runtime --timestamp -s "Developer ID Application: Your Name (TEAMID)" my-game.app`,
  then `ditto -c -k --keepParent my-game.app my-game.zip`,
  `xcrun notarytool submit my-game.zip --keychain-profile <profile> --wait`
  and `xcrun stapler staple my-game.app`.

Games installed through Steam are not quarantined, so Steam players are
not asked.

## Steam

Ember talks to Steam through Valve's Steamworks API: achievements, stats,
leaderboards, rich presence, the overlay, DLC ownership and cloud saves
are Spark calls (`steam.*`, see [scripting-api.md](scripting-api.md#steam)),
and online games can meet in Steam lobbies and play over Steam's relays
(`net.host_steam`, see [Online games](#online-games)). The Workshop is not
available yet.

**1. Tell the project.** In **File → Project Settings → Steam** enter the
App ID from the Steamworks partner site (480, Valve's *Spacewar*, works for
trying things) and declare the achievements, stats and leaderboards by
their API names, as on the partner site. Optional:

* *Cloud saves*: every `save.commit` is also written to Steam Cloud, and
  the newer copy is loaded. Turn on Steam Cloud for the app in Steamworks
  too (a byte quota and file count of a few MB and ~20 files is plenty).
* *Start through Steam*: a copy started outside Steam asks Steam to start
  the game and quits (Steam's DRM-free launch check). Leave it off while
  you test exports by hand.

**2. Try it in the editor.** Play mode talks to a *simulated Steam*: the
calls work and the console says what happened (`steam: achievement
unlocked: Winner`), a name the project does not declare is a warning, and
the lower half of the Steam tab shows what the game did (unlocked
achievements, stats, leaderboard scores, rich presence, overlay requests,
cloud files) for the rest of the editor session. **Reset** forgets it;
**Pretend Steam is not running** tries the game's non-Steam path
(`steam.available()` false). Automation: `steam.simulated`,
`steam.reset`, `steam.set_offline` over RPC.

**3. Export.** A game with an App ID is exported with the *Steam player*:
the player built with Steam support, plus Valve's library next to the
executable (`steam_api64.dll` on Windows, `libsteam_api.so` on Linux,
`libsteam_api.dylib` in `Contents/MacOS` of the macOS app). Editors from
`tools/build_dist.py` carry it in `players/<system>/steam/` and the export
picks it on its own; the export report says "Steam: App ID …". From a
source checkout, build it with

```sh
cargo build --profile dist -p ember-runtime --features steam --bin ember-player
```

(the export finds Valve's library in cargo's build folder). A game without
an App ID ships the plain player and no Valve files. No `steam_appid.txt`
is needed or written: the player passes the App ID itself, so an export
started by hand talks to the running Steam client as the game; an old
`steam_appid.txt` in the export folder is removed because it stops *Start
through Steam* from working.

Outside Steam (no client running, the account does not own the game, a
player without Steam) the game still runs: `steam.available()` is false,
every `steam.*` call does nothing, and the log says why
(`steam: off: …`).

**4. Upload with SteamPipe.** Create a depot per platform in Steamworks
(for example 1234561 for Windows, 1234562 for Linux, 1234563 for macOS),
install the Steamworks SDK's `steamcmd`, and describe the build in an app
build script that maps each export folder to its depot:

```
"AppBuild"
{
    "AppID" "1234560"
    "Desc" "1.0.0"
    "ContentRoot" "my_game-build/"
    "BuildOutput" "steam-output/"
    "Depots"
    {
        "1234561" { "FileMapping" { "LocalPath" "windows/*" "DepotPath" "." "recursive" "1" } }
        "1234562" { "FileMapping" { "LocalPath" "linux/*" "DepotPath" "." "recursive" "1" } }
        "1234563" { "FileMapping" { "LocalPath" "macos/*" "DepotPath" "." "recursive" "1" } }
    }
}
```

then `steamcmd +login <builder account> +run_app_build app_build.vdf +quit`
and set the build live on a branch in the Steamworks site. In the app's
*Installation → General* settings add a launch option per platform:
`my-game.exe` (Windows), `my-game` (Linux), `my-game.app` (macOS). Ship the
whole export folder per depot: the executable, its `.pak`, Valve's library
and the scripts library when there is one. Steam keeps the executable
permission on Linux and macOS.

Steam's own *Auto-Cloud* (no API) also works with any player: point it at
the save folder, `%APPDATA%/Ember/<identifier>/saves` on Windows,
`~/.local/share/ember/<identifier>/saves` on Linux and
`~/Library/Application Support/Ember/<identifier>/saves` on macOS.

## Online games

An exported game plays online with nothing extra to ship: the networking
([multiplayer.md](multiplayer.md)) is part of the player. What players need
depends on how they meet.

**On the same network (LAN).** The host picks Host; the others join the
host's LAN address, which the Multiplayer piece's status line shows
(`net.lan_address()`, for example `192.168.1.20:7777`). The first time a
game hosts, Windows asks whether to let it through the firewall: allow it
on *private* networks. macOS asks the same ("accept incoming network
connections"). Linux desktops usually have no firewall in the way; with
`ufw`, `sudo ufw allow 7777/udp`.

**Over the internet.** The host's router must pass the game's port to the
host's computer:

* The port is **UDP** (default **7777**, the Multiplayer script's `port`;
  `net.host(port)` in your own scripts). TCP forwarding is not enough.
* In the router's *port forwarding* (or *virtual server*) page, forward UDP
  7777 to the host computer's LAN address. Friends join the router's
  public address (search "what is my IP"), `203.0.113.7:7777`.
* Some connections cannot be reached at all (carrier-grade NAT on many
  mobile and some home connections). A rented server running the game with
  `--host` or a VPN such as Tailscale or ZeroTier (join the host's VPN
  address) works around it; so does Steam (below).
* Different versions of the game cannot play together: the host refuses
  players whose game has another identifier or **Project Settings →
  Version**. Raise the version with every update that changes scenes,
  prefabs or the messages scripts send.

Players who host should know that the others see their public IP address.

**Through Steam.** With `net.host_steam` / `net.join_steam` players never
deal with addresses, ports or firewalls: Steam's relays carry the traffic
(Steam Datagram Relay, also hiding IP addresses) and friends join from
their friends list or an invite. It needs the Steam export described above
(App ID, Steam player and Valve's library) and nothing more: no ports to
open, no Steamworks networking settings to change. Lobbies are
friends-only: friends join from their friends list (*Join Game*) or an
invite (`net.invite_friends()`), or with the id from `net.lobby()`.

**Command line.** `my-game --host 7777` (`--host 0`: any free port) starts
a game hosting, `my-game --join 203.0.113.7:7777` starts it joined, before
the first frame. Useful for shortcuts, LAN parties and testing several
copies on one computer.

## The web (not yet)

Ember does not export for the web. What a WebAssembly export would take, for
whoever picks it up:

* **Rendering**: wgpu runs on WebGPU (and WebGL2 with fewer features); the
  renderer's compute passes (GPU skinning, particles, SSAO) need WebGPU.
  winit has a web backend for the window and input.
* **Threads**: the player renders on a second thread and decodes assets in
  the background; browsers only allow threads with cross-origin isolation
  (special server headers) and `SharedArrayBuffer`, so a single-threaded
  frame loop is the realistic start.
* **Scripts**: the Cranelift JIT cannot generate code inside WebAssembly; the
  interpreter works, or the ahead-of-time C could be compiled to WebAssembly
  with the game (`spark/aot.md`).
* **Audio** (kira on cpal's Web Audio backend, started on the first click),
  **assets** (the `.pak` fetched over HTTP instead of read from disk),
  **saves** (browser storage instead of files), and no crash handler or
  minidumps. Physics (rapier) and navigation already build for WebAssembly.
