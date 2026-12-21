{ lib, rustPlatform, fetchFromGitHub, pkg-config, librsvg, coreutils
, wayland, libxkbcommon, cairo, pango, gdk-pixbuf, gtk3, glib
, dbus, ffmpeg, pipewire, libusb1, pam
# A local checkout instead of the GitHub release, e.g. `src = /home/me/prism;`
# (programs.prism.src in module.nix).
, src ? null
}:

let
  github = fetchFromGitHub {
    owner = "Hellcat5011";
    repo = "prism";
    rev = "76d16e092e09942388801ae5ab4e75b80091706b";
    hash = "sha256-XhEejSSLIsjQ2uGvH32elwoRzHLK/45DyB9BFloP0Ck=";
  };
  source = if src == null then github else lib.cleanSourceWith {
    inherit src;
    # The build folder and VCS data stay out of the store.
    filter = path: type: let b = baseNameOf path; in
      !(type == "directory" && (b == "target" || b == ".git")) && lib.cleanSourceFilter path type;
  };
in
rustPlatform.buildRustPackage {
  pname = "prism-shell";
  version = (lib.importTOML "${source}/Cargo.toml").workspace.package.version;
  src = source;
  cargoLock.lockFile = "${source}/Cargo.lock";

  nativeBuildInputs = [ pkg-config rustPlatform.bindgenHook librsvg ];
  buildInputs = [
    wayland libxkbcommon cairo pango gdk-pixbuf gtk3 glib
    dbus ffmpeg pipewire libusb1 pam
  ];

  doCheck = false;

  # The programs look in NixOS's places themselves (prism_common::sysdirs); only the
  # dependency list's probes still name /usr/share.
  postPatch = ''
    substituteInPlace crates/prism-common/src/deps.rs \
      --replace-quiet /usr/share/ /run/current-system/sw/share/
  '';

  # What install.sh copied into ~/.local, installed into the package instead.
  postInstall = ''
    share=$out/share/prism
    mkdir -p $share/scripts
    cp scripts/*.py scripts/*.sh $share/scripts/
    cp -r deploy $share/deploy
    install -Dm644 assets/wallpapers/prism.png $share/wallpapers/prism.png

    install -Dm644 deploy/prism-settings.desktop $out/share/applications/prism-settings.desktop
    install -Dm644 assets/logo/prism-app.svg $out/share/icons/hicolor/scalable/apps/prism.svg
    for s in 16 24 32 48 64 128 256 512; do
      mkdir -p $out/share/icons/hicolor/''${s}x$s/apps
      rsvg-convert -w $s -h $s assets/logo/prism-app.svg -o $out/share/icons/hicolor/''${s}x$s/apps/prism.png
    done
    install -Dm644 man/prism-ctl.1 $out/share/man/man1/prism-ctl.1
    install -Dm644 -t $out/share/fonts/truetype deploy/fonts/*.ttf

    install -Dm644 deploy/portal/prism.portal $out/share/xdg-desktop-portal/portals/prism.portal
    svc=org.freedesktop.impl.portal.desktop.prism.service
    install -Dm644 deploy/portal/$svc $out/share/dbus-1/services/$svc
    substituteInPlace $out/share/dbus-1/services/$svc \
      --replace-fail /bin/false ${coreutils}/bin/false

    # The PAM module (cargo names the cdylib lib*.so; NixOS's PAM lines use its store path).
    test -f $out/lib/libpam_prism_keyring.so
  '';

  meta = {
    description = "Rust Wayland desktop shell";
    license = lib.licenses.gpl3Plus;
    platforms = lib.platforms.linux;
  };
}
