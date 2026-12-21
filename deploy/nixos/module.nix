{ config, lib, pkgs, ... }:

let
  cfg = config.programs.prism;
  prism = pkgs.callPackage ./package.nix { src = cfg.src; };
  pamModule = "${prism}/lib/libpam_prism_keyring.so";
  prismKeyring = cfg.keyring.backend == "prism";
  # GSettings schemas: NixOS keeps them in per-package folders that only wrapped GTK apps see.
  schemaDirs = map (p: "${p}/share/gsettings-schemas/${p.name}")
    [ pkgs.gsettings-desktop-schemas pkgs.gtk3 ];
  # prismd with the schema folders in front of the manager's XDG_DATA_DIRS. The systemd user
  # manager keeps the environment it started with (it can outlive logins), so the session
  # variable alone may not reach prismd, prism-ui and matugen's hooks.
  # gdk-pixbuf's own loaders have no SVG (icon themes are mostly SVG): the loaders cache with
  # librsvg's, as programs.gdk-pixbuf builds it (also set for the session below).
  pixbufCache = config.environment.sessionVariables.GDK_PIXBUF_MODULE_FILE;
  prismdStart = pkgs.writeShellScript "prismd-start" ''
    export XDG_DATA_DIRS="${lib.concatStringsSep ":" schemaDirs}''${XDG_DATA_DIRS:+:$XDG_DATA_DIRS}"
    export GDK_PIXBUF_MODULE_FILE="${pixbufCache}"
    exec ${prism}/bin/prismd "$@"
  '';
in
{
  options.programs.prism = {
    enable = lib.mkEnableOption "Prism desktop shell";

    src = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      example = lib.literalExpression "/home/me/prism";
      description = ''
        The Prism checkout to build. Default: the one this module is in. Needed only when
        module.nix and package.nix were copied out of a checkout (e.g. into /etc/nixos).'';
    };

    user = lib.mkOption {
      type = lib.types.str;
      description = "User whose wallpaper and settings the greeter shows.";
    };

    greeter.enable = lib.mkEnableOption ''
      Prism's greetd greeter (prism-lock --greeter under cage). Replaces any other
      services.greetd.settings.default_session'';

    calendar.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Calendars: evolution-data-server and GNOME Online Accounts (Google, Microsoft,
        CalDAV), with gnome-online-accounts-gtk for signing in.'';
    };

    keyring = {
      backend = lib.mkOption {
        type = lib.types.enum [ "gnome" "prism" ];
        default = "gnome";
        description = ''
          Who provides org.freedesktop.secrets. "prism": switch on Settings > System > Use
          Prism's Keyring first (it copies gnome-keyring's items), then set this so login
          no longer starts gnome-keyring.'';
      };
      unlockAtLogin = lib.mkOption {
        type = lib.types.enum [ "off" "gnome" "prism" ];
        default = if prismKeyring then "prism" else "gnome";
        defaultText = lib.literalExpression ''if backend == "prism" then "prism" else "gnome"'';
        description = ''
          Which keyring the login password unlocks (login, greetd: greetd's PAM service
          includes login). NixOS builds /etc/pam.d, so Prism's Settings cannot change it.'';
      };
    };
  };

  config = lib.mkIf cfg.enable (lib.mkMerge [
    {
      assertions = [{
        assertion = cfg.keyring.unlockAtLogin != "prism" || prismKeyring;
        message = ''programs.prism.keyring.unlockAtLogin = "prism" needs keyring.backend = "prism".'';
      }];

      environment.systemPackages = [ prism ] ++ (with pkgs; [
        wireplumber pulseaudio networkmanager bluez brightnessctl ddcutil
        curl ffmpeg matugen wtype zbar plocate xdg-user-dirs xdg-utils
        gtk3 glib tesseract
        # Adwaita-dark for GTK3 programs (the file picker of xdg-desktop-portal-gtk): GTK3 has
        # only light Adwaita built in.
        gnome-themes-extra
        (python3.withPackages (ps: with ps; [ numpy pillow onnxruntime ]))
      ]);
      # /share/prism: assets; /lib: libpam_prism_keyring.so for Settings' checks;
      # /share/wayland-sessions: the greeter's session list.
      environment.pathsToLink = [ "/share/prism" "/lib" "/share/wayland-sessions" ];
      fonts.packages = [ prism ];

      systemd.user.services.prismd = {
        description = "Prism Desktop Shell Daemon";
        wantedBy = [ "graphical-session.target" ];
        partOf = [ "graphical-session.target" ];
        after = [ "graphical-session.target" ];
        wants = [ "xdg-desktop-autostart.target" ];
        before = [ "xdg-desktop-autostart.target" ];
        environment.PATH = lib.mkForce
          "/run/wrappers/bin:/etc/profiles/per-user/%u/bin:/run/current-system/sw/bin";
        serviceConfig = {
          ExecStart = prismdStart;
          Restart = "always";
          RestartSec = 1;
        };
      };

      # Replaces deploy/pam.d/prism (NixOS has no system-local-login).
      security.pam.services.prism = { };
      security.polkit.enable = true;
      # GSettings (EDS, icon theme) need dconf.
      programs.dconf.enable = true;
      # ... and the schemas: for the session too (terminals, scripts), besides prismd's start.
      environment.sessionVariables.XDG_DATA_DIRS = schemaDirs;
      programs.gdk-pixbuf.modulePackages = [ pkgs.librsvg ];

      xdg.portal = let
        prefs = {
          default = [ "gtk" ];
          # The file picker of xdg-desktop-portal-gnome is GTK4/libadwaita, so it looks like
          # Nautilus (color-scheme, matugen's gtk-4.0 colours); gtk's is GTK3. gtk when gnome's
          # is missing.
          "org.freedesktop.impl.portal.FileChooser" = [ "gnome" "gtk" ];
          "org.freedesktop.impl.portal.Screenshot" = [ "prism" ];
          "org.freedesktop.impl.portal.ScreenCast" = [ "prism" ];
          "org.freedesktop.impl.portal.Settings" = [ "prism" "gtk" ];
          "org.freedesktop.impl.portal.Inhibit" = [ "none" ];
        };
      in {
        enable = true;
        extraPortals = [ prism pkgs.xdg-desktop-portal-gtk pkgs.xdg-desktop-portal-gnome ];
        # mango and niri by name; common for any other compositor.
        config = { common = prefs; mango = prefs; niri = prefs; };
      };

      # Services Prism talks to.
      services.pipewire = { enable = true; pulse.enable = true; };
      networking.networkmanager.enable = true;
      # The VPN page imports .ovpn files through NetworkManager's OpenVPN plugin.
      networking.networkmanager.plugins = [ pkgs.networkmanager-openvpn ];
      # Members add and change connections (Wi-Fi, VPN imports) without a password prompt
      # per change; nmcli starts a new process each time, so polkit would ask every time.
      users.users.${cfg.user}.extraGroups = [ "networkmanager" ];
      hardware.bluetooth.enable = true;
      services.upower.enable = true;
      services.power-profiles-daemon.enable = lib.mkDefault true;
      services.udisks2.enable = true;

      # Phone sync (KDE Connect protocol).
      networking.firewall = {
        allowedTCPPortRanges = [ { from = 1714; to = 1764; } ];
        allowedUDPPortRanges = [ { from = 1714; to = 1764; } ];
      };

      # Battery charge limit for wheel users.
      services.udev.extraRules = ''
        ACTION=="add|change", SUBSYSTEM=="power_supply", KERNEL=="BAT*", TEST=="charge_control_end_threshold", RUN+="${pkgs.bash}/bin/sh -c '${pkgs.coreutils}/bin/chgrp wheel /sys%p/charge_control_end_threshold && ${pkgs.coreutils}/bin/chmod g+w /sys%p/charge_control_end_threshold'"
      '';
    }

    # ── Keyring ─────────────────────────────────────────────────────────
    (lib.mkIf (!prismKeyring) {
      services.gnome.gnome-keyring.enable = true;
    })
    (lib.mkIf prismKeyring {
      # Installed (the switch reads it to copy items back on "off") but never started at
      # login: a PAM-started gnome-keyring would take org.freedesktop.secrets back.
      environment.systemPackages = [ pkgs.gnome-keyring ];
      services.gnome.gnome-keyring.enable = lib.mkForce false;
    })
    (lib.mkIf (cfg.keyring.unlockAtLogin == "gnome") {
      security.pam.services.login.enableGnomeKeyring = true;
    })
    (lib.mkIf (cfg.keyring.unlockAtLogin != "gnome") {
      security.pam.services.login.enableGnomeKeyring = lib.mkForce false;
      security.pam.services.greetd.enableGnomeKeyring = lib.mkForce false;
    })
    (lib.mkIf (cfg.keyring.unlockAtLogin == "prism") {
      # As deploy/pam.d/prism-keyring-lines.sh adds them: auth keeps the password, session
      # hands it to prism-secretd --login-unlock. NixOS's `auth sufficient pam_unix` ends the
      # stack, so like gnome-keyring's line it sits between `unix-early` (optional, reads the
      # password) and `unix`; the session line comes after pam_systemd (user bus, runtime dir).
      security.pam.services.login.rules = let
        svc = config.security.pam.services.login;
        r = svc.rules;
      in {
        # NixOS only adds unix-early for its own keyring/fscrypt/... modules: as it defines it.
        auth.unix-early = {
          enable = true;
          control = "optional";
          modulePath = config.security.pam.pam_unixModulePath;
          settings = { nullok = svc.allowNullPassword; inherit (svc) nodelay; likeauth = true; };
          order = r.auth.unix.order - 200;
        };
        auth.prism_keyring = {
          control = "optional"; modulePath = pamModule;
          order = r.auth.unix.order - 100;
        };
        session.prism_keyring = {
          control = "optional"; modulePath = pamModule;
          order = r.session.systemd.order + 500;
        };
      };
    })
    (lib.mkIf prismKeyring {
      # A changed login password re-wraps Prism's keyring.
      # pam_unix sets the new password first; NixOS makes it `sufficient`, which would end the
      # stack before this line, so in passwd it is `required` (no other password module there).
      security.pam.services.passwd.rules.password = {
        unix.control = lib.mkForce "required";
        prism_keyring = {
          control = "optional"; modulePath = pamModule;
          order = config.security.pam.services.passwd.rules.password.unix.order + 500;
        };
      };
    })

    # ── Calendar ────────────────────────────────────────────────────────
    (lib.mkIf cfg.calendar.enable {
      services.gnome.evolution-data-server.enable = true;
      services.gnome.gnome-online-accounts.enable = true;
      environment.systemPackages = [ pkgs.gnome-online-accounts-gtk ];
    })

    # ── Greeter ─────────────────────────────────────────────────────────
    (lib.mkIf cfg.greeter.enable {
      services.greetd = {
        enable = true;
        settings.default_session = {
          command = "${pkgs.coreutils}/bin/env GDK_PIXBUF_MODULE_FILE=${pixbufCache} ${pkgs.cage}/bin/cage -s -- ${prism}/bin/prism-lock --greeter";
          user = "greeter";
        };
      };
      # prismd (as cfg.user) writes the greeter's snapshot and wallpaper here; the greeter
      # reads them.
      systemd.tmpfiles.rules = [ "d /var/lib/greetd/prism 0755 ${cfg.user} greeter -" ];
    })
  ]);
}
