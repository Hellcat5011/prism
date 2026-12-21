# Installing Prism

Short version in the [README](../README.md#-install). Everything else is here.

## Requirements

- **Rust** 1.88 or newer.
- **Libraries**: wayland-client, xkbcommon, cairo, pango/pangocairo, gdk-pixbuf, GTK 3 (`gdk`), PAM, FFmpeg
  (libavcodec, libavformat, libavutil, libswscale, libswresample) and PipeWire for the recorder, and libclang at
  build time (bindings for FFmpeg and PipeWire).
- **Runtime programs and services**. Each feature needs only its own. `prism-ctl deps` lists what is missing on
  this computer (the installer runs it at the end and offers to install it, and the setup guide's last page shows
  it). Packages are named as on Arch Linux:

| Program / service | Package | Used for |
|---|---|---|
| **Needed** | | |
| `wpctl` | `wireplumber` | Volume and microphone, the sound OSD |
| `pw-dump` | `pipewire` | Per-app mixer, Sound page, privacy indicator |
| `xdg-open` | `xdg-utils` | Opening files, folders and links |
| `gsettings` | `glib2` | Following the icon theme |
| `fc-list` | `fontconfig` | Font lists in Settings |
| xdg-desktop-portal | `xdg-desktop-portal` | Screen sharing, screenshots for apps, folder pickers |
| **Recommended** | | |
| `matugen` | `matugen-bin` (AUR) | Palette from the wallpaper |
| NetworkManager | `networkmanager` | Wi-Fi, Ethernet and VPN pages |
| BlueZ | `bluez bluez-utils` | Bluetooth page (when the computer has Bluetooth) |
| UPower | `upower` | Battery levels and low battery warnings |
| power-profiles-daemon | `power-profiles-daemon` | Power profiles, game mode |
| UDisks2 | `udisks2` | Mounting and ejecting USB drives |
| Secret Service | `gnome-keyring` | Calendar addresses in the keyring (and app passwords); not needed once Prism's own keyring is on (Settings > System) |
| `pkexec` | `polkit` | Changes that need your password (Prism is the polkit agent) |
| `ffmpeg` | `ffmpeg` | Trimming recordings, GIFs, joining downloaded videos |
| `curl` | `curl` | Weather, online calendars, sunset times, new release notifications |
| `pactl` | `libpulse` | Choosing sound devices and ports |
| `brightnessctl` | `brightnessctl` | Screen brightness (laptops) |
| **Optional** | | |
| `ddcutil` | `ddcutil` | Brightness of external monitors |
| `tesseract` | `tesseract tesseract-data-eng` | Copy text from the screen |
| `wtype` | `wtype` | Typing an emoji from the emoji picker |
| `plocate` | `plocate` | Finding files in Search (`pkexec updatedb` rebuilds the index) |
| `checkupdates` | `pacman-contrib` | Counting package updates |
| obexd | `bluez-obex` | Receiving files over Bluetooth |
| `python3` | `python` | Keybind viewer, wallpaper depth (installs its own venv) |
| `greetd`, `cage` | `greetd cage` | The login screen (greeter; the installer checks them when you set it up) |
| `awww` or `swww` | | Only when chosen instead of the built-in wallpaper daemon |
| KDE Connect app on the phone | | Phone sync (open UDP 1716 and TCP 1714-1764 in the firewall) |

Clipboard (ext-data-control), media control (MPRIS, `prism-ctl media play-pause|next|previous|stop` for media
keys), notifications and wallpaper resizing are built in; wl-clipboard, playerctl, libnotify and ImageMagick
are not needed. Also built in, each switched on in Settings: the wallpaper daemon (Wallpaper tab, replaces
awww/swww), monitor resolution, scale, rotation and adaptive sync (Display tab, replaces wlr-randr), and under
the System and Connections tabs an MPRIS bridge for MPD (mpd-mpris), the polkit agent (polkit-gnome), Wi-Fi/VPN password prompts
(nm-applet; with optional saving of VPN user names and passwords), Bluetooth file receiving (blueman) and
Network / Bluetooth tray icons (VPN, device and send-file menus). The Control Centre has a VPN page (connect,
filter, bulk import of .ovpn / WireGuard files through `nmcli`), Bluetooth devices have a Send button, and its
tiles are chosen in Settings > Notifications. Stop the program a service replaces before turning it on.

There are four ways to install. On Arch Linux and Arch-based systems (CachyOS, EndeavourOS, Manjaro once it
has caught up with Arch's FFmpeg and PipeWire), the pacman package is the simplest: nothing to compile, and
pacman brings in the libraries and keeps track of the files. On NixOS, use the module in `deploy/nixos/`
([below](#nixos-module)): it builds Prism and sets up the services, PAM and greeter from `configuration.nix`.

## Arch Linux: pacman package

Each [release](https://github.com/Hellcat5011/prism/releases) has `prism-shell-<version>-1-x86_64.pkg.tar.zst`,
built on an up-to-date Arch Linux by `.github/workflows/release.yml` from `deploy/arch/PKGBUILD`.

```bash
VER=0.3.9   # the release you want
curl -LO https://github.com/Hellcat5011/prism/releases/download/v$VER/prism-shell-$VER-1-x86_64.pkg.tar.zst
curl -LO https://github.com/Hellcat5011/prism/releases/download/v$VER/prism-shell-$VER-1-x86_64.pkg.tar.zst.sha256
sha256sum -c prism-shell-$VER-1-x86_64.pkg.tar.zst.sha256
sudo pacman -U prism-shell-$VER-1-x86_64.pkg.tar.zst
prism-setup          # once, as your user (not root)
```

The package puts the programs in `/usr/bin`, the rest in `/usr/share/prism`, and installs the user service,
the screen-sharing portal, the app icon, the Prism Settings launcher entry, the man page, the Pixel launcher
font, the lock screen's PAM service (`/etc/pam.d/prism`) and the keyring's login module
(`/usr/lib/security/pam_prism_keyring.so`) system-wide. Recommended and optional programs
from the table above are its optional dependencies (`pacman -Qi prism-shell` lists them).

`prism-setup` is the installer in package mode: it enables `prismd`, chooses the Prism portal for your desktop,
offers the battery charge limit rule and the login screen (greeter), and checks the run-time programs. It also
finds an earlier manual install in your home folder (which would run instead) and offers to remove it; your
settings stay. Compositor snippets are in `/usr/share/prism/deploy/`.

To update, install the new release's package the same way, then `systemctl --user restart prismd`.

To build the package yourself: copy `deploy/arch/PKGBUILD` and `deploy/arch/prism-shell.install` into an empty
directory and run `makepkg -si` there (it downloads the tagged sources; compiling takes a while, see below).

## Arch Linux: prebuilt archive (no root)

The same binaries for an install in your home folder (`~/.local`), like a source build: each release also has
`prism-<version>-x86_64.tar.gz` and its `.sha256`.

```bash
VER=0.3.9   # the release you want
curl -LO https://github.com/Hellcat5011/prism/releases/download/v$VER/prism-$VER-x86_64.tar.gz
curl -LO https://github.com/Hellcat5011/prism/releases/download/v$VER/prism-$VER-x86_64.tar.gz.sha256
sha256sum -c prism-$VER-x86_64.tar.gz.sha256
tar xzf prism-$VER-x86_64.tar.gz
cd prism-$VER-x86_64
./deploy/install.sh
systemctl --user enable --now prismd
```

To update, do the same with the new release.

The installer sees the prebuilt binaries and installs them without compiling; everything else is as below. When
a library they were built against is missing or of another version, it says which; update the system
(`sudo pacman -Syu`) or build from source. `deploy/package-release.sh` makes the same archive locally.

## NixOS: module

`deploy/nixos/module.nix` (with `package.nix` beside it) builds Prism with Nix and sets up what
`deploy/install.sh` does elsewhere: the `prismd` user service, run-time programs, fonts, the lock screen's PAM
service, polkit, PipeWire, Bluetooth, UPower, UDisks2 and the phone sync firewall ports. On top of that it
covers what NixOS does differently:

- **GSettings and SVG icons**: dconf, the GSettings schemas and a gdk-pixbuf loader cache with librsvg, for
  the session and for `prismd` itself (started through a small script that adds them), so Prism follows the
  icon theme and draws SVG icon themes. Without them `gsettings` says "No schemas installed" and icons are
  blank.
- **Portals**: Prism's portal (screenshots, screen sharing, settings), xdg-desktop-portal-gtk, and
  xdg-desktop-portal-gnome for the file picker (GTK4, so it looks like Nautilus and follows `color-scheme`
  and matugen's `gtk-4.0` colours; gtk's is used when gnome's is missing). The choices are written for
  `mango`, `niri` and every other desktop (`common`).
- **NetworkManager**: the OpenVPN plugin (the VPN page imports `.ovpn` files through it) and `user` in the
  `networkmanager` group, so adding connections does not ask for a password each time.
- **Themes**: `gnome-themes-extra`, so GTK3 programs can use `Adwaita-dark`
  (`gsettings set org.gnome.desktop.interface gtk-theme Adwaita-dark`); GTK3 ignores `color-scheme`.

`prism-ctl deps` still lists what is missing; install those through `configuration.nix`, not with pacman.

1. Get the sources and import the module in `/etc/nixos/configuration.nix`:

   ```bash
   git clone https://github.com/Hellcat5011/prism.git ~/prism
   ```

   ```nix
   {
     imports = [ ./hardware-configuration.nix /home/you/prism/deploy/nixos/module.nix ];

     programs.prism = {
       enable = true;
       user = "you";               # whose wallpaper and settings the greeter shows
       # greeter.enable = true;    # Prism's greetd login screen
       # keyring.backend = "prism";
     };

     environment.systemPackages = [ pkgs.mango ];   # or niri / hyprland
   }
   ```

   The module builds the checkout it is in, so this clone is what gets installed.

2. `sudo nixos-rebuild switch`, then log out and back in (or `systemctl --user start prismd`).

3. Include your compositor's snippet ([Compositor](#compositor)); the module links the deploy folder to
   `/run/current-system/sw/share/prism/deploy`.

After the first rebuild, log out and back in once: group membership and session variables reach only new
logins. After later rebuilds, `systemctl --user restart prismd` is enough (open apps keep running);
`journalctl --user -u prismd -f` shows its log.

**Updating**: `git pull` in the clone, then `sudo nixos-rebuild switch`. Each rebuild copies the checkout
into the Nix store (without `target/` and `.git`) and builds it; the first build takes a while (see the note
under [build from source](#any-distribution-build-from-source)).

**Copying the module elsewhere**: `module.nix` and `package.nix` may also live in `/etc/nixos/prism/`
(imported as `./prism/module.nix`), but then they are no longer inside a checkout, so
`programs.prism.src = /home/you/prism;` must say where it is. Without it the rebuild stops with
"package.nix is not inside a Prism checkout".

### Your own scripts

Most NixOS programs run through a wrapper, so their process name is not the program's: Ghostty runs as
`.ghostty-wrapped` and gnome-keyring as `.gnome-keyring-daemon-wrapped` (`/proc/<pid>/comm` keeps the first
15 characters, e.g. `.ghostty-wrappe`). A matugen hook such as `pkill -USR2 -x ghostty` (reload Ghostty's
colours) then finds nothing; match both names: `pkill -USR2 -x 'ghostty|\.ghostty-wrappe'`. Scripts that
change the theme with `gsettings` work once the module is in place (see GSettings above).

Fonts (Nerd Fonts and others) go in `fonts.packages`, e.g. `fonts.packages = [ pkgs.nerd-fonts.jetbrains-mono ];`,
then `systemctl --user restart prismd` so Prism's font lists see them.

### Options

| Option | Default | What it does |
|---|---|---|
| `programs.prism.enable` | `false` | Prism and the services it uses |
| `programs.prism.user` | (required) | The user whose wallpaper and settings the greeter shows |
| `programs.prism.src` | the checkout holding the module | The Prism checkout to build; needed only when the module files were copied out of one |
| `programs.prism.greeter.enable` | `false` | greetd with `cage -s -- prism-lock --greeter`, and `/var/lib/greetd/prism` for the user's snapshot |
| `programs.prism.calendar.enable` | `true` | evolution-data-server, GNOME Online Accounts and `gnome-online-accounts-gtk` (Settings > Desktop > Calendar Accounts) |
| `programs.prism.keyring.backend` | `"gnome"` | `"gnome"`: gnome-keyring. `"prism"`: Prism's keyring; login no longer starts gnome-keyring |
| `programs.prism.keyring.unlockAtLogin` | follows `backend` | `"off"`, `"gnome"` or `"prism"`: which keyring the login password unlocks (console login and greetd) |

### Greeter

`greeter.enable` sets `services.greetd.settings.default_session`, so remove any other greeter you set there
(tuigreet, regreet, ...), or the rebuild stops with "conflicting definition values". The session list comes
from `/run/current-system/sw/share/wayland-sessions`, filled by the compositor packages in
`environment.systemPackages`. Test it with `sudo systemctl restart greetd` from a TTY before rebooting.

### Keyring

NixOS builds `/etc/pam.d` from `configuration.nix`, so Prism's Settings cannot add its PAM lines there
(Settings > Greeter > Unlock Keyring at Login says which option to set instead). To move to Prism's keyring:

1. With the default `keyring.backend = "gnome"`, switch on Settings > System > Use Prism's Keyring. It copies
   gnome-keyring's items and takes over the Secret Service.
2. Set `programs.prism.keyring.backend = "prism";` and rebuild. Logging in then unlocks Prism's keyring
   (`pam_prism_keyring` in the `login` service, which greetd includes) and `passwd` keeps it in step with your
   password; gnome-keyring is no longer started at login.

To go back, switch it off in Settings (optionally copying the items back), then remove the `keyring.backend`
line and rebuild.

### Calendar

With `calendar.enable` (the default), EDS and GOA are registered with the session bus and systemd. Google and
Microsoft accounts are signed in through `gnome-online-accounts-gtk` (installed by the module), CalDAV ones in
Settings > Desktop > Calendar Accounts. The calendar addresses live in the Secret Service, so a keyring must be
running (either backend).

### Uninstall

Remove the import and the `programs.prism` block, rebuild, then delete what Prism keeps in your home if you no
longer want it: `~/.config/prism`, `~/.local/share/prism`, `~/.local/state/prism`, `~/.cache/prism`.

## Any distribution: build from source

```bash
git clone https://github.com/Hellcat5011/prism.git
cd prism
./deploy/install.sh
systemctl --user enable --now prismd
```

> **The build takes a while, and `prism-ui` longest.** Release builds use link-time optimisation and a single
> code unit per crate (`[profile.release]` in `Cargo.toml`) for smaller, faster binaries. Cargo can sit on
> `prism-ui` for several minutes with one CPU core busy: that is expected, it has not frozen. Later builds
> recompile only what changed. The prebuilt release above skips this.

The installer checks the build dependencies, builds the workspace and installs:
- the binaries (`prismd`, `prism-ui`, `prism-ctl`, `prism-native-host`, `prism-lock`, `prism-phoned`, `prism-mirror`, `prism-rec`,
  `prism-video`) to `~/.local/bin/`;
- helper scripts to `~/.local/share/prism/scripts/`, and Prism's own wallpaper (the logo on #1A1B26) to
  `~/.local/share/prism/wallpapers/prism.png`, shown on first start with the built-in wallpaper engine until you
  pick one;
- the `prism-ctl(1)` man page to `~/.local/share/man/man1/`;
- `prismd.service` to `~/.config/systemd/user/`.

At the end it checks the programs and services Prism uses at run time (the table above), lists what is missing
and offers to install it with `pacman`. The first time Prism starts, the setup guide opens by itself; its last
page lists anything still missing.

Run from a terminal, it asks whether to add `~/.local/bin` to your shell's PATH when it is missing (so `prism-ctl`
works from a terminal and from compositor keybinds), whether to install the lock screen's PAM service and the keyring's login module
(`/usr/local/lib/security/pam_prism_keyring.so`), and, on the first install, whether to set up the login screen (greeter, below). Nothing outside your home directory changes unless you say yes there.
`--greeter`, `--no-greeter` and `--yes` answer without asking; `--uninstall` and `--purge` remove Prism
(below).

Run it again to update (after `git pull`): it restarts `prismd` when it is running (apps you opened keep running) and offers to update
the greeter when it is installed. `prismd` starts `prism-ui` itself. Do not also start `prismd` from the compositor
config.

## Uninstall

Uninstalling stops `prismd` and removes what the installer put in place. It asks before each step that needs
`sudo`, and before deleting your settings and data.

**Installed from source or the prebuilt archive:** from the same folder you installed from,

```bash
./deploy/install.sh --uninstall     # keeps your settings and data unless you say otherwise
./deploy/install.sh --purge         # also deletes them, without asking
```

**Installed with the pacman package:**

```bash
prism-setup --uninstall             # or: prism-setup --purge
```

It removes your user's setup, then asks before removing the package itself (`sudo pacman -Rn prism-shell`).
Other users of the computer run `prism-setup --uninstall` before that. Avoid `pacman -Rns prism-shell`: `-s`
would also remove libraries such as FFmpeg and GTK when no other package depends on them, even if you use
them yourself.

What is removed:
- Prism's keyring, when it is on: gnome-keyring is given the keyring back first (the uninstaller offers to
  copy your passwords back into it); Prism's keyring files in `~/.local/share/prism/keyring` stay unless you
  purge;
- the programs in `~/.local/bin`, the helper scripts and default wallpaper in `~/.local/share/prism`, the
  `prismd` service, the portal files, the app icon, the launcher entry, the man page and the Pixel launcher
  font (a manual install; pacman removes the package's own);
- the portal choices file the installer wrote (`~/.config/xdg-desktop-portal/<desktop>-portals.conf`, only
  when unchanged) and the Firefox / LibreWolf native messaging files for Prism Downloads;
- with `sudo`, each after asking: `/etc/pam.d/prism`, the battery charge limit udev rule, the keyring lines
  Prism added to `/etc/pam.d/greetd` and `/etc/pam.d/passwd`, the keyring's login module in
  `/usr/local/lib/security`, and the greeter: your earlier greetd config is put back from its backup,
  then `/usr/local/bin/prism-lock`, `/usr/local/bin/prism-video` and `/var/lib/greetd/prism` are removed. With no
  backup to put back, the greeter stays (you could not log in without it); set another greeter in
  `/etc/greetd/config.toml` or switch display manager, then run the uninstaller again;
- the line the installer added to your shell's PATH, only if you say yes (other programs in `~/.local/bin`
  may need it).

**Packages are your choice.** Prism uses programs that are useful on their own (matugen, ddcutil, tesseract,
NetworkManager...), so the uninstaller never removes one by itself. On Arch-based systems it lists those that
are installed, numbered, and you type the numbers of the ones to remove separated by spaces, `all` for every
one, or just Enter to keep them all:

```
  1) matugen                      colours taken from the wallpaper (recommended)
  ...
 12) ddcutil                      brightness of external monitors (optional)
 13) tesseract tesseract-data-eng Copy text from the screen (optional)
  Numbers to remove, separated by spaces, "all", or Enter to keep them all: 1 13
```

Only those are removed, with `sudo pacman -Rns` (pacman shows the full list and asks once more), and the rest
stay. A chosen package that another installed package still needs is kept and the uninstaller says which
package needs it. Sound (PipeWire, WirePlumber), the desktop portal, xdg-utils, GLib and fontconfig are not
offered: the desktop needs them. Without a terminal, and with `--yes` or `--purge`, no package is removed.

Your settings and data are kept unless you say yes, or pass `--purge`: `~/.config/prism`,
`~/.local/share/prism`, `~/.local/state/prism`, `~/.cache/prism` and the wallpaper copies `~/.wa.jpg` and
`~/.wa-thumb.jpg`.

Left for you: the Prism lines in your compositor config and the matugen template. Calendar addresses stay in
your keyring, and a keyring renamed to "login" keeps that name. Remove the Prism Downloads extension in
Firefox's Add-ons page.

## Compositor

Include the snippet for your compositor. It sets up the keybinds and, for MangoWM, the layer rules (blur only behind cards).
`/path/to/prism` is the folder you installed from, `/usr/share/prism` with the pacman package, or
`/run/current-system/sw/share/prism` with the NixOS module:

| Compositor | Add to config |
|---|---|
| MangoWM (`~/.config/mango/config.conf`) | `source=/path/to/prism/deploy/prism-mango.conf` |
| Niri (`~/.config/niri/config.kdl`) | `include "/path/to/prism/deploy/prism-niri.kdl"` |
| Hyprland 0.55+ (`~/.config/hypr/hyprland.lua`) | `require("prism")`, after `ln -s /path/to/prism/deploy/prism-hyprland.lua ~/.config/hypr/prism.lua` |

`prismd` starts with `graphical-session.target`, so start Niri with `niri-session`. Older Hyprland releases may need
UWSM to reach that target.

`prismd.service` also starts `xdg-desktop-autostart.target`, which runs the XDG autostart entries
(`~/.config/autostart`, `/etc/xdg/autostart`) once per session. MangoWM does not run them otherwise. Do not also
launch those apps from the compositor config (`exec-once`, `dex -a`), or they run twice.

## Theme

Add the template in `deploy/matugen/prism-colors.json` to `~/.config/matugen/config.toml` as
`[templates.prism-rust]`, writing to `~/.config/prism/colors.json`.

## Firefox extension (Prism Downloads)

Install **Prism Downloads** from addons.mozilla.org (https://addons.mozilla.org/en-US/firefox/addon/prism-downloads/), also linked from
Settings > Downloads, or build it yourself: `deploy/package-extension.sh` writes
`target/extension/prism-downloads-<version>.xpi` (signing steps in the script), and `about:debugging` > This
Firefox > Load Temporary Add-on (`extension/manifest.json`) loads it until Firefox restarts. Nothing else to set
up: `prismd` registers `prism-native-host` with Firefox and LibreWolf when they are installed
(`~/.mozilla/native-messaging-hosts/prism_downloads.json`). The extension shows "Connected to Prism" in its
settings once Prism runs.

## Lock screen and greeter (optional, needs root)

```bash
# PAM service for the lock screen (otherwise "login" is used)
sudo install -Dm644 deploy/pam.d/prism /etc/pam.d/prism

# Check your password works before relying on the lock screen
prism-lock --check-auth

# Greeter (needs greetd and cage): answer yes when the installer asks, or pass --greeter.
# Through sudo it installs prism-lock to /usr/local/bin, /var/lib/greetd/prism
# and deploy/greetd/config.toml as /etc/greetd/config.toml (the old one backed up)
./deploy/install.sh --greeter
```

## Prism's keyring at login (optional)

Settings > System > Use Prism's Keyring replaces gnome-keyring with Prism's own keyring. With the keyring's
login module installed (the package does it; the installer offers it with sudo), switching on also asks once
for your password to add two marked lines to `/etc/pam.d/greetd`, so logging in through greetd unlocks the
keyring, and one to `/etc/pam.d/passwd`, so the keyring keeps your login password when you change it with
`passwd`. Switching off takes them out again (and puts back gnome-keyring's lines if switching on removed
them); Settings > Greeter > Unlock Keyring at Login turns the greetd part on and off. The module never stops a
login: whatever happens it leaves the decision to the rest of the stack, and it does nothing for users who have
not switched. Other display managers and console logins do not unlock it; the keyring then asks for its
password the first time an app needs it.

Test the greeter from a TTY (`sudo systemctl restart greetd`) before rebooting. The greeter reads the wallpaper,
palette and settings that Prism copies into `/var/lib/greetd/quickshell-greeter` (a directory your user must be able
to write to, e.g. through a shared group).
