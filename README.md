<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/logo/prism-lockup-light.png">
    <img src="assets/logo/prism-lockup.png" alt="Prism" width="420">
  </picture>
</p>

# Prism

> A native Rust Wayland desktop shell for **MangoWM**, with config snippets for **Niri** and **Hyprland**.
> Runs on **Arch Linux** (pacman package) and **NixOS** (module), and builds from source elsewhere.

Launcher, search, notification center, bar, dock, desktop widgets, lock screen, greeter and more in one shell.
It draws with cairo/pango straight into Wayland layer surfaces, runs one resident UI process and sits at 0% CPU
when idle. It started as a Quickshell/QML shell.

> [!WARNING]
> **Vibe Coded Project:** This is a fully vibe-coded project. If you are uncomfortable with this, please feel free to ignore this repository.

## 📸 Screenshots

Click the picture, the arrows or a thumbnail to go through them.

<p align="center"><a href="docs/gallery/02.md"><img src="assets/screenshots/desktop-with-widgets.jpg" alt="Desktop: widgets, the Prism bar, synced lyrics"></a></p>

<p align="center"><a href="docs/gallery/29.md">◀ Previous</a> &nbsp;·&nbsp; <b>1 / 29</b> &nbsp;·&nbsp; Desktop: widgets, the Prism bar, synced lyrics &nbsp;·&nbsp; <a href="docs/gallery/02.md">Next ▶</a></p>

<p align="center">
<a href="docs/gallery/01.md"><img src="assets/screenshots/thumbs/desktop-with-widgets.jpg" width="88" alt="Desktop: widgets, the Prism bar, synced lyrics" title="Desktop: widgets, the Prism bar, synced lyrics"></a>
<a href="docs/gallery/02.md"><img src="assets/screenshots/thumbs/bar-styles.jpg" width="88" alt="Bar styles: Classic, Prism, Halftone, Terminal, Constellation" title="Bar styles: Classic, Prism, Halftone, Terminal, Constellation"></a>
<a href="docs/gallery/03.md"><img src="assets/screenshots/thumbs/spotlight-search.jpg" width="88" alt="Spotlight search" title="Spotlight search"></a>
<a href="docs/gallery/04.md"><img src="assets/screenshots/thumbs/launcher-classic.jpg" width="88" alt="Launcher: Classic" title="Launcher: Classic"></a>
<a href="docs/gallery/05.md"><img src="assets/screenshots/thumbs/launcher-slices.jpg" width="88" alt="Launcher: Slices" title="Launcher: Slices"></a>
<a href="docs/gallery/06.md"><img src="assets/screenshots/thumbs/launcher-spectrum.jpg" width="88" alt="Launcher: Spectrum" title="Launcher: Spectrum"></a>
<a href="docs/gallery/07.md"><img src="assets/screenshots/thumbs/launcher-deck.jpg" width="88" alt="Launcher: Deck" title="Launcher: Deck"></a>
<a href="docs/gallery/08.md"><img src="assets/screenshots/thumbs/launcher-pixel.jpg" width="88" alt="Launcher: Pixel" title="Launcher: Pixel"></a>
<a href="docs/gallery/09.md"><img src="assets/screenshots/thumbs/notification-center.jpg" width="88" alt="Control Centre" title="Control Centre"></a>
<a href="docs/gallery/10.md"><img src="assets/screenshots/thumbs/calendar.jpg" width="88" alt="Calendar" title="Calendar"></a>
<a href="docs/gallery/11.md"><img src="assets/screenshots/thumbs/phone.jpg" width="88" alt="Phone" title="Phone"></a>
<a href="docs/gallery/12.md"><img src="assets/screenshots/thumbs/settings.jpg" width="88" alt="Settings" title="Settings"></a>
<a href="docs/gallery/13.md"><img src="assets/screenshots/thumbs/wallpaper-selector.jpg" width="88" alt="Wallpaper selector" title="Wallpaper selector"></a>
<a href="docs/gallery/14.md"><img src="assets/screenshots/thumbs/clipboard.jpg" width="88" alt="Clipboard history" title="Clipboard history"></a>
<a href="docs/gallery/15.md"><img src="assets/screenshots/thumbs/keybinds.jpg" width="88" alt="Keybind viewer" title="Keybind viewer"></a>
<a href="docs/gallery/16.md"><img src="assets/screenshots/thumbs/power-cards.jpg" width="88" alt="Power menu: Floating Cards" title="Power menu: Floating Cards"></a>
<a href="docs/gallery/17.md"><img src="assets/screenshots/thumbs/power-glide.jpg" width="88" alt="Power menu: Glide Bar" title="Power menu: Glide Bar"></a>
<a href="docs/gallery/18.md"><img src="assets/screenshots/thumbs/power-split.jpg" width="88" alt="Power menu: Split Panel" title="Power menu: Split Panel"></a>
<a href="docs/gallery/19.md"><img src="assets/screenshots/thumbs/power-shutters.jpg" width="88" alt="Power menu: Shutters" title="Power menu: Shutters"></a>
<a href="docs/gallery/20.md"><img src="assets/screenshots/thumbs/power-orbit.jpg" width="88" alt="Power menu: Orbit" title="Power menu: Orbit"></a>
<a href="docs/gallery/21.md"><img src="assets/screenshots/thumbs/lockscreen.jpg" width="88" alt="Lock screen: Classic" title="Lock screen: Classic"></a>
<a href="docs/gallery/22.md"><img src="assets/screenshots/thumbs/lockscreen-stencil.jpg" width="88" alt="Lock screen: Stencil" title="Lock screen: Stencil"></a>
<a href="docs/gallery/23.md"><img src="assets/screenshots/thumbs/lockscreen-sentence.jpg" width="88" alt="Lock screen: Sentence" title="Lock screen: Sentence"></a>
<a href="docs/gallery/24.md"><img src="assets/screenshots/thumbs/lockscreen-aperture.jpg" width="88" alt="Lock screen: Aperture" title="Lock screen: Aperture"></a>
<a href="docs/gallery/25.md"><img src="assets/screenshots/thumbs/lockscreen-tide.jpg" width="88" alt="Lock screen: Tide" title="Lock screen: Tide"></a>
<a href="docs/gallery/26.md"><img src="assets/screenshots/thumbs/lockscreen-ink.jpg" width="88" alt="Lock screen: Ink" title="Lock screen: Ink"></a>
<a href="docs/gallery/27.md"><img src="assets/screenshots/thumbs/lockscreen-fireflies.jpg" width="88" alt="Lock screen: Fireflies" title="Lock screen: Fireflies"></a>
<a href="docs/gallery/28.md"><img src="assets/screenshots/thumbs/lockscreen-halftone.jpg" width="88" alt="Lock screen: Halftone" title="Lock screen: Halftone"></a>
<a href="docs/gallery/29.md"><img src="assets/screenshots/thumbs/lockscreen-rings.jpg" width="88" alt="Lock screen: Rings" title="Lock screen: Rings"></a>
</p>

## ✨ Features

- **Launcher and Spotlight search** in four designs (Classic, Slices, Spectrum, Deck): apps, files, calculator,
  unit conversion, commands and web search.
- **Notification center and server**: history, quick toggles, Wi-Fi, Bluetooth, VPN and sound pages, actions,
  inline replies, do-not-disturb.
- **Bar and dock**: the bar in five styles (Classic, Prism, Halftone, Terminal, Constellation), each showing
  volume, brightness and notifications its own way; auto-hide for both.
- **Desktop widgets** with several looks each: clocks, calendar, media player with synced lyrics, weather, notes,
  timer, phone, batteries, a cat. They can blur the wallpaper or sit behind its foreground (depth mask).
- **Lock screen and greeter** in nine designs, video wallpapers, wallpaper filters and Material You colours from
  [matugen](https://github.com/InioX/matugen).
- **Screenshots, recording and OCR**, a colour picker, and a desktop portal for screen sharing in apps.
- **Phone sync** with the [KDE Connect](https://kdeconnect.kde.org/) Android app: notifications, media,
  clipboard, files and remote input.
- **Download manager** with the [Prism Downloads](https://addons.mozilla.org/en-US/firefox/addon/prism-downloads/)
  Firefox extension, which also saves the videos a page plays.
- **Prism's own keyring** (opt-in, Settings > System): a Secret Service that replaces gnome-keyring, with
  Argon2id and authenticated encryption, per-app access prompts, unlocked when you log in through greetd
  (`pam_prism_keyring`) and locked and unlocked together with Prism's lock screen. Switching it on copies your passwords over; switching it off brings gnome-keyring back.
- **Everyday tools**: clipboard history, emoji picker, Alt+Tab switcher, power menu, keybind viewer, calendars,
  blue light filter, idle dimming, game mode, update and drive notifications, polkit and keyring prompts.
- **New release notifications**: Prism tells you once when a newer release is published here (Settings >
  System > New Prism Releases); the notification opens the release page and updating stays up to you.
- **Settings** for all of it, with live apply and undo, and a first-time setup guide.

## 📦 Install

**Arch Linux (pacman package):**

```bash
VER=0.3.9
curl -LO https://github.com/Hellcat5011/prism/releases/download/v$VER/prism-shell-$VER-1-x86_64.pkg.tar.zst
sudo pacman -U prism-shell-$VER-1-x86_64.pkg.tar.zst
prism-setup          # once, as your user
```

**NixOS (module):** clone the repository, then in `/etc/nixos/configuration.nix`:

```nix
imports = [ /home/you/prism/deploy/nixos/module.nix ];
programs.prism = { enable = true; user = "you"; };
```

`sudo nixos-rebuild switch` builds the clone (log out and back in after the first time); `git pull` and
rebuild again to update. The module also sets up what NixOS does differently (GSettings schemas, SVG icons,
portals and the GTK4 file picker, NetworkManager's OpenVPN plugin). Greeter, keyring and calendar options are in
[docs/INSTALL.md](docs/INSTALL.md#nixos-module).

**Any distribution (from source):**

```bash
git clone https://github.com/Hellcat5011/prism.git && cd prism
./deploy/install.sh
systemctl --user enable --now prismd
```

Then include your compositor's snippet from `deploy/` (`prism-mango.conf`, `prism-niri.kdl` or
`prism-hyprland.lua`). The prebuilt archive, requirements, checksums, uninstalling, the greeter and the Firefox
extension are in [docs/INSTALL.md](docs/INSTALL.md).

## ⚙️ Use

- Settings: `prism-ctl settings toggle`. Everything is kept in `~/.config/prism/config.json` and reloaded live.
- Every command: `prism-ctl --help` or `man prism-ctl` (launcher, search, notifications, screenshots, lock,
  volume, brightness, media...).
- Logs: `journalctl --user -u prismd -f`.

## 📄 License

[GPL-3.0-or-later](LICENSE). The bundled Pixelify Sans font is under the SIL Open Font License
(`deploy/fonts/PixelifySans-OFL.txt`).
