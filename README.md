# T3 Code Rune

A native desktop client for coding agents. It comes with a local T3 Code server.
**This is an unofficial fork. T3 Tools, Inc. does not make, maintain or endorse it.**

## Install

Download a package from [Releases](https://github.com/vkpdeveloper/t3code-rune/releases).

- **Linux x64** (Ubuntu 24.04 or compatible) - Run `sudo apt install ./t3-code-rune-*.deb` or make the AppImage executable with `chmod +x *.AppImage` and open it.
- **Mac with Apple silicon** - Open the DMG and drag the app to Applications. Builds without a Developer ID may be blocked. If you trust the download, try opening it once, then choose **System Settings > Privacy & Security > Open Anyway**.
- **Windows x64** - Run the unsigned .exe installer. If SmartScreen warns about an unknown publisher, verify that the file came from this repository’s Releases page. If you trust it, select **More info** and then **Run anyway**.

The app downloads new versions from Releases by itself and asks you to restart. To turn that off, open **Settings > About > Automatic updates**. Versions before 0.1.3 do not update, so install a newer one by hand once.

Data goes in `~/.t3-code-rune` unless you set `T3CODE_HOME`. The app can handle `t3code://` links. Check your default handler if you also use the official app.

## Build

Install Git, Rust with rustup, [Vite+](https://viteplus.dev/) and Node.js 26.15.1.
On Mac install Xcode. On Windows use Git Bash with MSVC Build Tools and NSIS on PATH.
On Ubuntu install `build-essential pkg-config cmake libasound2-dev libfontconfig-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev libvulkan-dev imagemagick`.

```sh
(cd apps/desktop-rune && cargo build --release --locked)
scripts/build-server.sh
scripts/package.sh
```

Packages go in `out/`. Linux also builds an AppImage when `appimagetool` is on PATH.
The server script fetches the [pinned fork](scripts/server-rev) for its matching bot features. It then applies [the patches](scripts/server-patches) that the pinned commit does not have yet. It packages Node and the server without the web UI. For development, build the server once, then run `cargo run --locked` in `apps/desktop-rune`.

## Licence

Based on [T3 Code](https://github.com/pingdotgg/t3code), copyright 2026 T3 Tools Inc.
The [MIT licence](LICENSE) covers the source code only. T3 names, logos and branding belong to T3 Tools, Inc. Third-party assets and software retain their own licences.

## Privacy

T3 Code Rune does not send usage data: it starts its server with `T3CODE_TELEMETRY_ENABLED=false`. If you sign in to T3 Connect, you use a service run by T3 Tools, Inc., and [their privacy policy](https://t3.codes/privacy-policy) applies.
